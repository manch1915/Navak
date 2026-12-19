//! One take inside one leased desktop view. Only acknowledgements cross owner IPC.
use super::*;
use navak_artifacts::recording::{MAX_FRAMES, MAX_INPUT_BYTES, MAX_TOTAL_PIXELS, PreparedGif};
use navak_ipc::{
    PreviewRecordAction as Action, PreviewRecordReply as Reply, PreviewRecordRequest as Request,
};
use std::num::NonZeroU64;

const SAVE_WINDOW: Duration = Duration::from_secs(60);
// Starts before the pin request. A helper that receives no release destroys its
// controller after five seconds, including if the engine itself has stopped.
const PIN_WINDOW: Duration = Duration::from_secs(3);

// A waiter can conclusively expire a preparation only by winning the same CAS
// the publisher uses before entering the OS call. It never waits on disk locks.
#[derive(Debug, Default)]
struct SavePhase(std::sync::atomic::AtomicU8);

impl SavePhase {
    const PREPARING: u8 = 0;
    const PUBLISHING: u8 = 1;
    const EXPIRED: u8 = 2;

    fn enter(&self, deadline: tokio::time::Instant) -> Result<(), RpcError> {
        if tokio::time::Instant::now() >= deadline {
            return Err(save_expired());
        }
        self.0
            .compare_exchange(
                Self::PREPARING,
                Self::PUBLISHING,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .map(|_| ())
            .map_err(|_| save_expired())
    }
    fn expire(&self) -> Reply {
        if self.0.compare_exchange(
            Self::PREPARING,
            Self::EXPIRED,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        ) == Err(Self::PUBLISHING)
        {
            Reply::SaveUncertain
        } else {
            Reply::SaveExpired
        }
    }
}

// If the async view driver is dropped while the bounded worker is queued, the
// helper is being closed. The worker must not begin after its grant is gone.
struct PinLifetime(Arc<SavePhase>);
impl Drop for PinLifetime {
    fn drop(&mut self) {
        self.0.expire();
    }
}

#[derive(Clone, Debug)]
pub(super) struct Operation {
    pub(super) request: Request,
    pub(super) epoch: u64,
    deadline: tokio::time::Instant,
    phase: Arc<SavePhase>,
}

async fn wait_preparation<T>(
    deadline: tokio::time::Instant,
    stop: &CancellationToken,
    worker: tokio::task::JoinHandle<Result<T, navak_artifacts::recording::RecordingError>>,
) -> Result<T, RpcError> {
    tokio::select! { biased;
        _=stop.cancelled()=>Err(stale()),
        _=tokio::time::sleep_until(deadline)=>Err(save_expired()),
        result=worker=>result.map_err(|_|unavailable())?.map_err(|_|unavailable()),
    }
}
fn save_expired() -> RpcError {
    RpcError::conflict("preview recording save expired")
}

#[derive(Default)]
pub(super) struct Recorder {
    pub(super) epoch: u64,
    last: u64,
    current: Option<Take>,
}
impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Recorder")
    }
}
struct Take {
    ticket: NonZeroU64,
    tab: u32,
    document: NonZeroU64,
    stop: CancellationToken,
    frames: Vec<Vec<u8>>,
    bytes: usize,
    size: Option<(u32, u32)>,
    saving: bool,
}
impl Recorder {
    pub(super) fn invalidate(&mut self) {
        if let Some(take) = self.current.take() {
            take.stop.cancel();
        }
        self.epoch = self.epoch.saturating_add(1);
    }
    pub(super) fn cancel(&mut self, ticket: u64) {
        if ticket >= self.last {
            self.last = ticket;
            self.invalidate();
        }
    }
    fn start(&mut self, req: Request, epoch: u64, document: NonZeroU64) -> Result<Reply, RpcError> {
        if self.epoch != epoch
            || self.current.is_some()
            || req.ticket.get() <= self.last
            || req.frames != 0
        {
            return Err(stale());
        }
        self.last = req.ticket.get();
        self.current = Some(Take {
            ticket: req.ticket,
            tab: req.tab.get(),
            document,
            stop: CancellationToken::new(),
            frames: vec![],
            bytes: 0,
            size: None,
            saving: false,
        });
        Ok(Reply::Active { frames: 0 })
    }
    fn take(&mut self, req: Request, epoch: u64) -> Result<&mut Take, RpcError> {
        self.current
            .as_mut()
            .filter(|t| self.epoch == epoch && t.ticket == req.ticket && t.tab == req.tab.get())
            .ok_or_else(stale)
    }
    fn editable(&mut self, req: Request, epoch: u64) -> Result<&mut Take, RpcError> {
        self.take(req, epoch).and_then(|t| {
            if !t.saving && t.frames.len() == usize::from(req.frames) {
                Ok(t)
            } else {
                Err(stale())
            }
        })
    }
    fn confirmed(
        &mut self,
        req: Request,
        epoch: u64,
        observed: Option<NonZeroU64>,
    ) -> Result<NonZeroU64, RpcError> {
        let expected = self.take(req, epoch)?.document;
        if observed != Some(expected) {
            self.invalidate();
            return Err(stale());
        }
        Ok(expected)
    }
    fn add(&mut self, req: Request, epoch: u64, png: Vec<u8>) -> Result<Reply, RpcError> {
        let t = self.editable(req, epoch)?;
        let size = process::capture::dimensions(&png).ok_or_else(unavailable)?;
        let count = t.frames.len() + 1;
        if count > MAX_FRAMES
            || t.size.is_some_and(|s| s != size)
            || png.len() > MAX_INPUT_BYTES - t.bytes
            || u64::from(size.0) * u64::from(size.1) * count as u64 > MAX_TOTAL_PIXELS
        {
            return Err(RpcError::bad_request(
                "preview recording exceeds its frame or size limit",
            ));
        }
        t.bytes += png.len();
        t.size = Some(size);
        t.frames.push(png);
        Ok(Reply::Active {
            frames: count as u16,
        })
    }
}
impl View {
    pub(super) fn recorder(&self) -> std::sync::MutexGuard<'_, Recorder> {
        self.recorder.lock().unwrap_or_else(|e| e.into_inner())
    }
}
impl BrowserViews {
    pub(super) async fn recording_heartbeat(view: &View, helper: &mut process::Helper) -> Outcome {
        let enrolled = {
            let guard = view.recorder();
            guard
                .current
                .as_ref()
                .map(|t| (guard.epoch, t.tab, t.document))
        };
        if let Some((epoch, tab, document)) = enrolled {
            let observed = helper.frame_document(tab).await?;
            if observed != Some(document) {
                let mut guard = view.recorder();
                if guard.epoch == epoch {
                    guard.invalidate();
                }
            }
            Ok(())
        } else {
            helper.ping().await
        }
    }

    pub(crate) async fn record(
        &self,
        ctx: &ConnectionContext,
        req: Request,
    ) -> Result<Reply, RpcError> {
        if !ctx.role().is_owner() || !ctx.is_desktop_window() || ctx.is_closed() {
            return Err(navak_ipc::roles::forbidden("preview.record"));
        }
        let key = Key(ctx.id(), req.view_id.get());
        if req.action == Action::Cancel {
            // Cancel independently of the helper queue, including during compression.
            let state = self.state();
            if !state.is_current(key) {
                return Err(stale());
            }
            let mut guard = state.current.as_ref().ok_or_else(stale)?.recorder();
            if guard.current.as_ref().is_some_and(|t| {
                req.ticket >= t.ticket && (t.ticket != req.ticket || t.tab != req.tab.get())
            }) {
                return Err(stale());
            }
            guard.cancel(req.ticket.get());
            return Ok(Reply::Cancelled);
        }
        let deadline = tokio::time::Instant::now() + SAVE_WINDOW;
        let phase = Arc::new(SavePhase::default());
        let dispatch = self.request(key, |ack| {
            Control::Record(
                Operation {
                    request: req,
                    epoch: 0,
                    deadline,
                    phase: phase.clone(),
                },
                ack,
            )
        });
        if req.action != Action::Save {
            return dispatch.await;
        }
        // The waiter's timeout never waits for a filesystem call or its commit guards.
        // A queued Save observes the closed acknowledgement. An executing Save checks
        // this same deadline in its worker and immediately before issuing the rename.
        match tokio::time::timeout_at(deadline, dispatch).await {
            Ok(Err(_)) if tokio::time::Instant::now() >= deadline => Ok(phase.expire()),
            Ok(Err(_))
                if phase.0.load(std::sync::atomic::Ordering::SeqCst) == SavePhase::PUBLISHING =>
            {
                Ok(Reply::SaveUncertain)
            }
            Ok(result) => result,
            Err(_) => Ok(phase.expire()),
        }
    }

    pub(super) async fn record_action(
        &self,
        op: Operation,
        open: &Opening,
        origin: &ViewOrigin,
        lease: &Arc<navak_preview::ViewLease>,
        helper: &mut process::Helper,
    ) -> Result<Reply, RpcError> {
        let Operation {
            request: req,
            epoch,
            deadline,
            phase,
        } = op;
        let view = &open.view;
        let tab = req.tab.get();
        if req.action == Action::Save && tokio::time::Instant::now() >= deadline {
            return Err(save_expired());
        }
        let observed = helper
            .frame_document(tab)
            .await
            .inspect_err(|_| view.stop.cancel())?;
        if req.action == Action::Start {
            return view
                .recorder()
                .start(req, epoch, observed.ok_or_else(stale)?);
        }
        if req.action == Action::Check {
            let mut r = view.recorder();
            return if r.confirmed(req, epoch, observed).is_ok() {
                Ok(Reply::Active {
                    frames: r.editable(req, epoch)?.frames.len() as u16,
                })
            } else {
                Ok(Reply::Cancelled)
            };
        }
        let document = view.recorder().confirmed(req, epoch, observed)?;
        match req.action {
            Action::Start | Action::Check => Err(stale()),
            Action::Cancel => Err(stale()),
            Action::Add => {
                if view.recorder().editable(req, epoch)?.frames.len() >= MAX_FRAMES {
                    return Err(stale());
                }
                let png = helper
                    .capture(tab, document)
                    .await
                    .inspect_err(|_| view.stop.cancel())?
                    .ok_or_else(unavailable)?;
                open.verify(origin).await?;
                view.recorder().add(req, epoch, png)
            }
            Action::Save => {
                let dir = view.session.recording_dir(&self.records_dir)?;
                let permit = self
                    .encoding
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| RpcError::conflict("recording encoder busy"))?;
                let (frames, stop) = {
                    let mut guard = view.recorder();
                    let take = guard.editable(req, epoch)?;
                    if take.frames.is_empty() {
                        return Err(RpcError::bad_request("recording has no frames"));
                    }
                    take.saving = true;
                    (std::mem::take(&mut take.frames), take.stop.clone())
                };
                let worker_view = view.clone();
                let worker_ctx = open.ctx.clone();
                let cancelled = stop.clone();
                let worker = tokio::task::spawn_blocking(move || {
                    let prepared = PreparedGif::stage_while(&dir, frames, || {
                        !cancelled.is_cancelled()
                            && tokio::time::Instant::now() < deadline
                            && !worker_view.stop.is_cancelled()
                            && !worker_ctx.is_closed()
                            && worker_view.session.lease.is_current()
                            && worker_view
                                .recorder()
                                .take(req, epoch)
                                .is_ok_and(|t| t.saving)
                    })?;
                    Ok((prepared, permit))
                });
                let (staged, permit) = wait_preparation(deadline, &stop, worker).await?;
                open.verify(origin).await?;
                if stop.is_cancelled() || tokio::time::Instant::now() >= deadline {
                    return Err(stale());
                }
                let pin_deadline = deadline.min(tokio::time::Instant::now() + PIN_WINDOW);
                if !helper
                    .pin_document(tab, document)
                    .await
                    .inspect_err(|_| view.stop.cancel())?
                {
                    return Err(stale());
                }
                let lifetime = PinLifetime(phase.clone());
                let views = self.clone();
                let view = view.clone();
                let ctx = open.ctx.clone();
                let pid = open.pid;
                let lease = lease.clone();
                let mut worker = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    let state = views.state();
                    if !state.is_current(view.key) || !state.ready {
                        return Err(stale());
                    }
                    let mut guard = view.recorder();
                    let take = guard.take(req, epoch)?;
                    if !take.saving || take.document != document {
                        return Err(stale());
                    }
                    let file = view
                        .session
                        .lease
                        .if_current(|| {
                            lease.if_current(|| {
                                ctx.if_registered_desktop(pid, || {
                                    phase.enter(pin_deadline)?;
                                    staged.publish().map_err(|_| unavailable())
                                })
                            })
                        })
                        .flatten()
                        .flatten()
                        .ok_or_else(stale)??;
                    Ok(Reply::Saved {
                        path: file.to_string_lossy().into_owned(),
                    })
                });
                let publish = tokio::select! {
                    biased;
                    result=&mut worker => match result.unwrap_or_else(|_| Err(unavailable())) {
                        Err(_) if tokio::time::Instant::now() >= pin_deadline => Ok(lifetime.0.expire()),
                        other => other,
                    },
                    _=tokio::time::sleep_until(pin_deadline) => {
                        let status = lifetime.0.expire();
                        if status == Reply::SaveUncertain {
                            // A running rename cannot be interrupted. Close the pinned
                            // controller instead of permitting a replacement document.
                            open.view.stop.cancel();
                            return Ok(status);
                        }
                        Ok(status)
                    },
                    _=stop.cancelled() => {
                        if lifetime.0.expire() == Reply::SaveUncertain {
                            open.view.stop.cancel();
                            return Ok(Reply::SaveUncertain);
                        }
                        Err(stale())
                    },
                };
                // The native STA denies top-level navigation through the last
                // filesystem call. On a failed release the driver closes the job.
                drop(lifetime);
                helper
                    .release_document(tab, document)
                    .await
                    .inspect_err(|_| open.view.stop.cancel())?;
                publish
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn req(ticket: u64, action: Action, frames: u16) -> Request {
        Request {
            view_id: 1u64.try_into().unwrap(),
            tab: 2u32.try_into().unwrap(),
            ticket: ticket.try_into().unwrap(),
            action,
            frames,
        }
    }
    #[tokio::test]
    async fn a_preparation_deadline_cancels_but_an_issued_rename_reports_unknown() {
        let deadline = tokio::time::Instant::now() + SAVE_WINDOW;
        let expired = SavePhase::default();
        assert_eq!(expired.expire(), Reply::SaveExpired);
        assert!(expired.enter(deadline).is_err());

        let phase = Arc::new(SavePhase::default());
        let worker = phase.clone();
        let (entered, issued) = oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        let task = tokio::task::spawn_blocking(move || {
            worker.enter(deadline).unwrap();
            entered.send(()).unwrap();
            held.recv().unwrap();
        });
        issued.await.unwrap();
        assert_eq!(phase.expire(), Reply::SaveUncertain);
        release.send(()).unwrap();
        task.await.unwrap();

        let abandoned = Arc::new(SavePhase::default());
        drop(PinLifetime(abandoned.clone()));
        assert!(abandoned.enter(deadline).is_err());
    }

    #[test]
    fn save_rechecks_the_original_document_even_when_the_same_tab_stays_active() {
        let mut r = Recorder::default();
        let first = NonZeroU64::MIN;
        let replacement = NonZeroU64::new(2).unwrap();
        for (ticket, observed) in [(1, Some(replacement)), (2, None)] {
            let epoch = r.epoch;
            r.start(req(ticket, Action::Start, 0), epoch, first)
                .unwrap();
            let save = req(ticket, Action::Save, 1);
            r.take(save, epoch).unwrap().saving = true;
            assert!(r.confirmed(save, epoch, Some(first)).is_ok());
            assert!(r.confirmed(save, epoch, observed).is_err());
            assert!(r.current.is_none());
        }
    }

    #[tokio::test]
    async fn queued_reload_retires_the_epoch_before_the_final_document_ack_can_publish() {
        let (_, manager) = super::super::tests::fixture().await;
        let views = BrowserViews::new(std::path::PathBuf::new());
        let mut view = super::super::tests::view(&manager, 1, 1);
        let (tx, mut rx) = mpsc::channel(1);
        Arc::get_mut(&mut view).unwrap().controls = tx;
        views.state().reserve(view.clone()).unwrap();
        views.state().ready = true;
        let doc = NonZeroU64::MIN;
        view.recorder()
            .start(req(1, Action::Start, 0), 0, doc)
            .unwrap();
        let reload = views.control(view.key, PageCommand::Reload);
        tokio::pin!(reload);
        let msg = tokio::select! {biased;
            _=&mut reload=>panic!("reload answered before dispatch"),
            received=rx.recv()=>received.unwrap()
        };
        assert!(
            view.recorder()
                .confirmed(req(1, Action::Save, 1), 0, Some(doc))
                .is_err()
        );
        let Control::Page(PageCommand::Reload, answer) = msg else {
            panic!("unexpected action")
        };
        answer.send(Ok(())).unwrap();
        reload.await.unwrap();
    }

    #[tokio::test]
    async fn expired_or_cancelled_preparation_discards_a_late_result_without_a_second_worker() {
        for cancel in [false, true] {
            let encoders = Arc::new(Semaphore::new(1));
            let permit = encoders.clone().try_acquire_owned().unwrap();
            let (started, ready) = oneshot::channel();
            let (release, blocked) = std::sync::mpsc::channel();
            let (dropped, cleaned) = oneshot::channel();
            struct Staging(Option<oneshot::Sender<()>>);
            impl Drop for Staging {
                fn drop(&mut self) {
                    self.0.take().unwrap().send(()).unwrap();
                }
            }
            let worker = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                started.send(()).unwrap();
                blocked.recv().unwrap();
                Ok(Staging(Some(dropped)))
            });
            ready.await.unwrap();
            let stop = CancellationToken::new();
            let now = tokio::time::Instant::now();
            let deadline = if cancel {
                stop.cancel();
                now + SAVE_WINDOW
            } else {
                now
            };
            assert!(wait_preparation(deadline, &stop, worker).await.is_err());
            assert!(encoders.clone().try_acquire_owned().is_err());
            release.send(()).unwrap();
            cleaned.await.unwrap();
            assert!(encoders.try_acquire_owned().is_ok());
        }
    }

    #[test]
    fn stale_recording_cannot_resume_after_cover_cancel_or_a_different_tab() {
        let mut r = Recorder::default();
        assert!(
            r.start(req(1, Action::Start, 0), 0, NonZeroU64::MIN)
                .is_ok()
        );
        let add = req(1, Action::Add, 0);
        assert!(
            r.editable(
                Request {
                    tab: 3u32.try_into().unwrap(),
                    ..add
                },
                0
            )
            .is_err()
        );
        r.invalidate();
        assert!(r.editable(add, 0).is_err());
        assert!(
            r.start(req(1, Action::Start, 0), 1, NonZeroU64::MIN)
                .is_err()
        );
        assert!(
            r.start(req(2, Action::Start, 0), 1, NonZeroU64::MIN)
                .is_ok()
        );
        r.cancel(1);
        assert!(r.editable(req(2, Action::Save, 0), 1).is_ok());
        r.cancel(2);
        assert!(r.current.is_none());
    }
}
