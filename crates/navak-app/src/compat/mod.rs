//! The compatibility check of the agent CLI, without the interface
//! (protocol 1.40): what the engine last found (`compat.status`), "Check
//! now" (`compat.check`) and the end of a check (`compat.checked`).
//!
//! `compat.check` answers only when the check ends, which may take long:
//! the call times out first, and the model then waits for
//! `compat.checked` instead of calling the check failed.

pub(crate) mod browser;
pub mod strings;
pub mod view;

use navak_ipc::CompatStatus;

use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId, TailRefusal};
use crate::resources::COMPAT_REQUESTS;

/// Why the line says something went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompatProblem {
    /// The engine is older than protocol 1.40.
    Unsupported,
    /// No check command is set (`bad_request` on `compat.check`).
    NotConfigured,
    /// The call failed.
    Failed(ActionError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Status,
    Check,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum WebViewRuntime {
    #[default]
    Checking,
    Installed(String),
    Missing,
    ReadFailed,
}

impl WebViewRuntime {
    fn action(&self) -> Option<CompatAction> {
        match self {
            Self::Missing => Some(CompatAction::OpenRuntimePage),
            Self::ReadFailed => Some(CompatAction::RetryRuntime),
            Self::Checking | Self::Installed(_) => None,
        }
    }
}

impl From<std::io::Result<Option<String>>> for WebViewRuntime {
    fn from(result: std::io::Result<Option<String>>) -> Self {
        match result {
            Ok(Some(version)) => Self::Installed(version),
            Ok(None) => Self::Missing,
            Err(_) => Self::ReadFailed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompatAction {
    CheckCli,
    OpenRuntimePage,
    RetryRuntime,
}

/// The model. See the module documentation.
#[derive(Debug, Default)]
pub struct Compat {
    runtime: WebViewRuntime,
    status: Option<CompatStatus>,
    pending: Vec<(RequestId, Asked)>,
    /// A check was asked and its answer did not come in time: its end
    /// comes as `compat.checked`.
    waiting: bool,
    problem: Option<CompatProblem>,
    next_request: u64,
}

impl Compat {
    pub(crate) fn has_webview_runtime(&self) -> bool {
        matches!(self.runtime, WebViewRuntime::Installed(_))
    }

    /// Nothing read.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether an answer is this model's.
    pub fn owns(request: RequestId) -> bool {
        (COMPAT_REQUESTS..crate::settings_view::telegram::REQUESTS).contains(&request.0)
    }

    fn ask(&mut self, op: PanelOp, asked: Asked) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(COMPAT_REQUESTS + self.next_request);
        self.pending.push((request, asked));
        PanelRequest { request, op }
    }

    /// What the engine last said.
    pub fn status(&self) -> Option<&CompatStatus> {
        self.status.as_ref()
    }

    /// What went wrong.
    pub fn problem(&self) -> Option<CompatProblem> {
        self.problem
    }

    /// Whether a check runs now, by the engine or by this window's ask.
    pub fn running(&self) -> bool {
        self.waiting
            || self.status.as_ref().is_some_and(|status| status.running)
            || self.pending.iter().any(|(_, asked)| *asked == Asked::Check)
    }

    /// Whether "Check now" can be pressed.
    pub fn can_check(&self) -> bool {
        !self.running() && self.problem != Some(CompatProblem::Unsupported)
    }

    fn actions(&self) -> impl Iterator<Item = CompatAction> {
        self.can_check()
            .then_some(CompatAction::CheckCli)
            .into_iter()
            .chain(self.runtime.action())
    }

    /// Reads the status, unless a read is under way.
    pub fn read(&mut self) -> Option<PanelRequest> {
        if self
            .pending
            .iter()
            .any(|(_, asked)| *asked == Asked::Status)
        {
            return None;
        }
        Some(self.ask(PanelOp::CompatStatus, Asked::Status))
    }

    /// "Check now".
    pub fn check(&mut self) -> Option<PanelRequest> {
        if !self.can_check() {
            return None;
        }
        self.problem = None;
        Some(self.ask(PanelOp::CompatCheck, Asked::Check))
    }

    /// `compat.checked`: a check ended.
    pub fn on_checked(&mut self, status: CompatStatus) {
        self.waiting = false;
        self.status = Some(status);
    }

    /// The engine answered.
    pub fn on_answer(&mut self, request: RequestId, outcome: Result<PanelReply, ActionError>) {
        let Some(at) = self.pending.iter().position(|(asked, _)| *asked == request) else {
            return;
        };
        let (_, asked) = self.pending.remove(at);
        match outcome {
            Ok(PanelReply::Compat(status)) => {
                if asked == Asked::Check {
                    self.waiting = false;
                }
                self.status = Some(*status);
            }
            Ok(PanelReply::TailRefused { refusal, .. }) => {
                self.problem = Some(match refusal {
                    TailRefusal::Unsupported => CompatProblem::Unsupported,
                    TailRefusal::BadRequest => CompatProblem::NotConfigured,
                    _ => CompatProblem::Failed(ActionError::Rejected),
                });
            }
            // A check longer than the call's time: it still runs.
            Err(ActionError::Unknown) if asked == Asked::Check => self.waiting = true,
            Ok(_) => self.problem = Some(CompatProblem::Failed(ActionError::Failed)),
            Err(error) => self.problem = Some(CompatProblem::Failed(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use navak_ipc::CompatRun;

    use super::*;

    fn status(running: bool, passed: Option<bool>) -> CompatStatus {
        CompatStatus {
            configured: true,
            cli_version: Some("2.1.0".to_owned()),
            last: passed.map(|passed| CompatRun {
                cli_version: "2.1.0".to_owned(),
                passed,
                exit_code: Some(i32::from(!passed)),
                started_at: 1,
                took_ms: 900,
                output_tail: String::new(),
            }),
            running,
        }
    }

    #[test]
    fn the_runtime_version_download_link_and_retry_follow_the_local_probe() {
        use CompatAction::{CheckCli, OpenRuntimePage, RetryRuntime};

        let mut compat = Compat::new();
        let options = |model: &Compat| model.actions().collect::<Vec<_>>();
        assert_eq!(options(&compat), [CheckCli]);

        compat.runtime = Ok(Some("131.0.2903.99".to_owned())).into();
        assert_eq!(
            compat.runtime,
            WebViewRuntime::Installed("131.0.2903.99".to_owned())
        );
        assert_eq!(options(&compat), [CheckCli]);

        compat.runtime = Ok(None).into();
        assert_eq!(compat.runtime, WebViewRuntime::Missing);
        assert_eq!(options(&compat), [CheckCli, OpenRuntimePage]);

        compat.runtime = Err(std::io::ErrorKind::PermissionDenied.into()).into();
        assert_eq!(compat.runtime, WebViewRuntime::ReadFailed);
        assert_eq!(options(&compat), [CheckCli, RetryRuntime]);

        compat.check().expect("the CLI check starts independently");
        assert_eq!(options(&compat), [RetryRuntime]);
    }

    #[test]
    fn a_long_check_waits_for_its_event_and_a_missing_command_is_said() {
        let mut compat = Compat::new();
        let read = compat.read().expect("the status is read");
        assert!(Compat::owns(read.request));
        assert_eq!(compat.read(), None, "one read at a time");
        compat.on_answer(
            read.request,
            Ok(PanelReply::Compat(Box::new(status(false, None)))),
        );
        let check = compat.check().expect("a check can start");
        assert_eq!(check.op.method(), "compat.check");
        assert!(compat.running() && compat.check().is_none());
        // The call timed out: the check runs on, its end comes as an event.
        compat.on_answer(check.request, Err(ActionError::Unknown));
        assert!(compat.running() && compat.problem().is_none());
        compat.on_checked(status(false, Some(false)));
        assert!(!compat.running());
        assert_eq!(
            compat
                .status()
                .and_then(|s| s.last.as_ref())
                .map(|r| r.passed),
            Some(false)
        );
        let again = compat.check().expect("again");
        compat.on_answer(
            again.request,
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::BadRequest,
                message: String::new(),
            }),
        );
        assert_eq!(compat.problem(), Some(CompatProblem::NotConfigured));
    }
}
