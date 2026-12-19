use super::*;
use process::Helper;

impl LocalVoice {
    async fn launch(&self, model: &'static ModelSpec) -> Result<Helper> {
        #[cfg(test)]
        if let Some(fixture) = &self.fixture {
            return fixture.spawn();
        }
        let paths = self.paths.clone();
        let prepared = tokio::task::spawn_blocking(move || process::prepare(&paths, model))
            .await
            .map_err(|_| VoiceError::Unavailable)??;
        Helper::spawn(prepared)
    }

    fn idle_limit(&self) -> Duration {
        #[cfg(test)]
        if let Some(fixture) = &self.fixture {
            return fixture.idle;
        }
        navak_voice::DEFAULT_IDLE_EXIT
    }

    fn recording_limit(&self) -> Duration {
        #[cfg(test)]
        if let Some(fixture) = &self.fixture {
            return fixture.recording;
        }
        Duration::from_secs(navak_voice::MAX_RECORDING_SECS.into())
    }

    async fn wait_for_release(
        &self,
        worker: &Worker,
        child: &mut Helper,
        mut release: oneshot::Receiver<Finish>,
    ) -> Option<Finish> {
        tokio::select! {
            biased;
            _ = worker.stop.cancelled() => return None,
            _ = child.unsolicited() => return None,
            _ = tokio::time::sleep(self.recording_limit()) => {},
            ack = &mut release => return ack.ok(),
        }
        // Keep the recorded phrase only after the helper confirms the device is closed.
        // A release during the acknowledgement stays queued in its own oneshot.
        tokio::select! {
            biased;
            _ = worker.stop.cancelled() => return None,
            sealed = timeout(Duration::from_secs(2), child.seal()) => sealed.ok()?.ok()?,
        }
        tokio::select! {
            biased;
            _ = worker.stop.cancelled() => None,
            _ = child.unsolicited() => None,
            _ = tokio::time::sleep(self.idle_limit()) => None,
            ack = release => ack.ok(),
        }
    }

    // An idle timeout and a new press can become ready on the same scheduler tick.
    fn retire_if_idle(&self, worker: &Arc<Worker>) -> bool {
        let mut state = self.state();
        if state
            .same_worker(worker)
            .is_some_and(|s| s.active.is_some())
        {
            return false;
        }
        worker.stop.cancel();
        true
    }

    pub(super) async fn drive(
        &self,
        worker: &Arc<Worker>,
        mut rx: mpsc::Receiver<Work>,
    ) -> Result<()> {
        // A new connection/model can take over while the old job is being reaped.
        // It may not open a second microphone until the old job is empty.
        let _permit = tokio::select! {
            biased;
            _ = worker.stop.cancelled() => return Ok(()),
            permit = self.exclusive.acquire() => permit.map_err(|_| VoiceError::Unavailable)?,
        };
        if self.state().stopped {
            return Ok(());
        }
        let mut helper: Option<Helper> = None;
        let mut recording = false;
        loop {
            let work = if let Some(child) = helper.as_mut() {
                tokio::select! {
                    biased;
                    _ = worker.stop.cancelled() => break,
                    _ = child.unsolicited() => {
                        // The helper also exits on its own idle clock. If a press just arrived,
                        // reap it before starting a fresh helper for that pending press.
                        if self.retire_if_idle(worker) { break; }
                        if let Some(old) = helper.take() { self.reap(old, false).await?; }
                        continue;
                    }
                    next = rx.recv() => next,
                    _ = tokio::time::sleep(self.idle_limit()) => {
                        if self.retire_if_idle(worker) { break; }
                        continue;
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    _ = worker.stop.cancelled() => break,
                    next = rx.recv() => next,
                }
            };
            let Some(Work {
                take,
                started,
                release,
            }) = work
            else {
                break;
            };
            let start = async {
                if helper.is_none() {
                    let child = helper.insert(self.launch(worker.model).await?);
                    #[cfg(test)]
                    if self.fixture.is_some() {
                        child.skip_test_banner().await?;
                    }
                    child.ready().await?;
                }
                if worker.stop.is_cancelled() {
                    return Err(VoiceError::Stale);
                }
                helper
                    .as_mut()
                    .ok_or(VoiceError::Unavailable)?
                    .start()
                    .await
            };
            let result = tokio::select! {
                biased;
                _ = worker.stop.cancelled() => Err(VoiceError::Stale),
                result = timeout(START_LIMIT, start) => result.unwrap_or(Err(VoiceError::Unavailable)),
            };
            if !self.started(worker, take, started, result) {
                break;
            }
            let Some(child) = helper.as_mut() else { break };
            recording = true;
            let Some(answer) = self.wait_for_release(worker, child, release).await else {
                break;
            };
            recording = false;
            let result = tokio::select! {
                biased;
                _ = worker.stop.cancelled() => Err(VoiceError::Stale),
                result = timeout(FINISH_LIMIT, child.finish()) => result.unwrap_or(Err(VoiceError::Unavailable)),
            };
            if !self.finished(worker, take, answer, result) {
                break;
            }
        }
        worker.stop.cancel();
        if let Some(child) = helper {
            self.reap(child, recording).await?;
        }
        Ok(())
    }

    async fn reap(&self, child: Helper, recording: bool) -> Result<()> {
        let result = child.stop(recording).await;
        if result.is_err() {
            // Retire the service before handing out the global capture permit.
            self.state().stopped = true;
        }
        result
    }

    fn started(
        &self,
        worker: &Arc<Worker>,
        take: u64,
        reply: oneshot::Sender<Result<()>>,
        result: Result<()>,
    ) -> bool {
        let mut state = self.state();
        let active = state
            .same_worker(worker)
            .and_then(|s| s.active.as_mut())
            .filter(|a| a.take == take && !worker.stop.is_cancelled());
        let Some(active) = active else {
            let _ = reply.send(Err(VoiceError::Stale));
            return false;
        };
        active.ready = result.is_ok();
        if !active.ready {
            worker.stop.cancel();
        }
        reply.send(result).is_ok() && active.ready
    }

    fn finished(
        &self,
        worker: &Arc<Worker>,
        take: u64,
        reply: Finish,
        result: Result<String>,
    ) -> bool {
        let mut state = self.state();
        let slot = state.same_worker(worker).filter(|s| {
            !worker.stop.is_cancelled() && s.active.as_ref().is_some_and(|a| a.take == take)
        });
        let Some(slot) = slot else {
            let _ = reply.send(Err(VoiceError::Stale));
            return false;
        };
        let ok = result.is_ok();
        if ok {
            slot.active = None;
            state.delivery = Some((worker.peer, take));
        } else {
            worker.stop.cancel();
        }
        // The reply channel belongs only to this release; slot and check are still locked.
        if reply.send(result).is_err() {
            state.delivery = None;
            worker.stop.cancel();
        }
        !worker.stop.is_cancelled() && ok
    }
}
