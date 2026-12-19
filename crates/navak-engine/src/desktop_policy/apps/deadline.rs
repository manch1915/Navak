use super::*;
use std::future::Future;
use tokio::sync::oneshot;

pub(super) type Published = (DesktopApps, Vec<audit::TargetTags>);

fn expired() -> RpcError {
    RpcError::new(
        ErrorCode::Unavailable,
        "desktop application list deadline expired",
    )
}

/// Leave time to encode and send the frame to the ordinary 30-second IPC client.
const REQUEST_TIME: Duration = Duration::from_secs(25);

#[derive(Clone, Copy)]
pub(super) struct Budget(Instant);
impl Budget {
    pub(super) fn started(at: Instant) -> Self {
        Self(at + REQUEST_TIME)
    }
    pub(super) fn phase(self, max: Duration) -> Self {
        Self(self.0.min(Instant::now() + max))
    }
    pub(super) fn open(self) -> bool {
        Instant::now() < self.0
    }
    pub(super) async fn wait<T>(self, work: impl Future<Output = T>) -> Result<T, RpcError> {
        if !self.open() {
            return Err(expired());
        }
        let value = tokio::time::timeout_at(self.0.into(), work)
            .await
            .map_err(|_| expired())?;
        if self.open() {
            Ok(value)
        } else {
            Err(expired())
        }
    }
    pub(super) async fn admit(
        self,
        slot: &DesktopSlot,
        session: &SessionId,
    ) -> Result<DesktopReadPermit, RpcError> {
        self.wait(slot.admit(session))
            .await?
            .ok_or_else(|| RpcError::conflict("desktop reader queue is busy"))
    }
}

/// The result channel remains owned by this request. A timed-out consumer closes it
/// before checking for a reply which already won the publication race.
pub(super) struct Delivery {
    pub(super) budget: Budget,
    sender: oneshot::Sender<Published>,
}
impl Delivery {
    pub(super) fn channel(budget: Budget) -> (Self, oneshot::Receiver<Published>) {
        let (sender, receiver) = oneshot::channel();
        (Self { budget, sender }, receiver)
    }
    pub(super) fn send(
        self,
        page: Published,
        permit: Option<&DesktopReadPermit>,
    ) -> Result<(), RpcError> {
        let Self { budget, sender } = self;
        if !budget.open() {
            return Err(expired());
        }
        let captions = !page.1.is_empty();
        let deliver = || budget.open() && sender.send(page).is_ok();
        let sent = if captions {
            permit.is_some_and(|right| right.retain_on_delivery(budget.0, deliver))
        } else {
            deliver()
        };
        sent.then_some(())
            .ok_or_else(|| if budget.open() { refused() } else { expired() })
    }
}
pub(super) fn received(
    status: Result<(), RpcError>,
    mut answer: oneshot::Receiver<Published>,
) -> Result<Published, RpcError> {
    answer.close();
    answer
        .try_recv()
        .map_err(|_| status.err().unwrap_or_else(missing))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::Poll;
    #[tokio::test]
    async fn preparation_and_queue_use_one_deadline_and_abandoned_delivery_cannot_retain() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = navak_mcp::Gateway::start(
            navak_core::mcp::McpConfig::default(),
            navak_mcp::GatewayOptions::new("synthetic-budget-gateway", dir.path()),
        )
        .await
        .unwrap();
        let slot = gateway.install_desktop().unwrap();
        let a = SessionId("holder".into());
        let b = SessionId("waiter".into());
        assert!(slot.admit(&a).await.unwrap().retain());
        let now = Instant::now();
        // Model 22 of the 25 seconds already spent preparing a page, then enter a real occupied queue.
        let budget = Budget::started(now - Duration::from_secs(22));
        assert_eq!(budget.phase(WORK_TIMEOUT).0, budget.0);
        let (finish_preparation, prepared) = oneshot::channel::<()>();
        let queued = async {
            budget.wait(prepared).await?.map_err(|_| missing())?;
            budget.admit(&slot, &b).await
        };
        tokio::pin!(queued);
        std::future::poll_fn(|cx| {
            assert!(queued.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        assert!(gateway.status()[0].queue.is_empty());
        finish_preparation.send(()).unwrap();
        std::future::poll_fn(|cx| {
            assert!(queued.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        assert_eq!(gateway.status()[0].queue[0].client, b.as_str());
        assert!(
            tokio::time::timeout(Duration::from_secs(6), queued)
                .await
                .unwrap()
                .is_err()
        );
        assert!(gateway.status()[0].queue.is_empty());
        assert!(
            gateway
                .release(&gateway.desktop_name().unwrap(), a.as_str())
                .unwrap()
        );
        let page = || {
            (
                DesktopApps {
                    apps: Vec::new(),
                    next_after_pid: None,
                },
                vec![audit::TargetTags::from_binding(
                    &b,
                    &AppId::new("C:/owned/fixture.exe", None),
                    "fixture-ref",
                )],
            )
        };
        let held = slot.admit(&b).await.unwrap();
        assert!(!held.retain_on_delivery(budget.0, || panic!("expired lease published")));
        let (late, receiver) = Delivery::channel(budget);
        assert!(late.send(page(), Some(&held)).is_err());
        assert!(received(Ok(()), receiver).is_err());
        let (abandoned, receiver) = Delivery::channel(Budget::started(Instant::now()));
        assert!(received(Err(expired()), receiver).is_err());
        assert!(abandoned.send(page(), Some(&held)).is_err());
        drop(held);
        assert!(gateway.status().is_empty());
        let request_ticket = Arc::new(slot.admit(&b).await.unwrap());
        let stalled_worker = Arc::downgrade(&request_ticket);
        let next = slot.admit(&a);
        tokio::pin!(next);
        std::future::poll_fn(|cx| {
            assert!(next.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        // A delayed native finalizer retains only this weak handle after the caller leaves.
        drop(request_ticket);
        let next = next.await.unwrap();
        assert!(stalled_worker.upgrade().is_none());
        let (stale, receiver) = Delivery::channel(Budget::started(Instant::now()));
        assert!(
            stale
                .send(page(), stalled_worker.upgrade().as_deref())
                .is_err()
        );
        assert!(received(Ok(()), receiver).is_err());
        drop(next);
        assert!(gateway.status().is_empty());
        let held = slot.admit(&b).await.unwrap();
        let (published, receiver) = Delivery::channel(Budget::started(Instant::now()));
        published.send(page(), Some(&held)).unwrap();
        assert!(received(Err(expired()), receiver).is_ok());
        drop(held);
        assert_eq!(
            gateway.status()[0].lease_holder.as_deref(),
            Some(b.as_str())
        );
        gateway.shutdown(Duration::from_secs(1)).await;
    }
}
