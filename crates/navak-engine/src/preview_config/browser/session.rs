use navak_core::model::SessionId;
use navak_ipc::RpcError;
use navak_sessions::{PreviewSessionLease, SessionManager};
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub(super) struct ViewSession {
    pub(super) id: SessionId,
    pub(super) lease: PreviewSessionLease,
}

impl ViewSession {
    pub(super) fn new(manager: &SessionManager, id: SessionId) -> Result<Self, RpcError> {
        let lease = manager.preview_lease(&id).ok_or_else(super::stale)?;
        Ok(Self { id, lease })
    }

    pub(super) fn recording_dir(&self, root: &std::path::Path) -> Result<PathBuf, RpcError> {
        let id = self.id.as_str();
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(super::stale());
        }
        Ok(root.join(format!("session-{id}")))
    }

    /// The actor owns the lease. The row separately binds this session to
    /// its actual project, including when a newly created session is asleep.
    pub(super) async fn project(&self, manager: &SessionManager) -> Result<PathBuf, RpcError> {
        let root = manager.preview_project(&self.id).await.map_err(|error| {
            RpcError::new(
                crate::handler::sessions_error(error).code,
                "preview session unavailable",
            )
        })?;
        if !self.lease.is_current() {
            return Err(super::stale());
        }
        Ok(root)
    }

    pub(super) async fn while_open<T>(
        &self,
        stop: &CancellationToken,
        driver: impl Future<Output = T>,
    ) -> T {
        tokio::pin!(driver);
        tokio::select! {
            biased;
            () = self.lease.revoked() => { stop.cancel(); driver.await }
            result = &mut driver => result,
        }
    }
}
