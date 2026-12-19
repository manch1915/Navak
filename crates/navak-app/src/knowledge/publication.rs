//! The desktop prepares a review for one displayed version. Sending is owned by the outbox.
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId, TailRefusal};
use navak_core::model::SessionId;
use navak_ipc::{PublicationReply, PublicationRequest, PublicationStatus};

use super::Ids;
pub(super) const REQUESTS: u64 = super::ARTIFACT_REQUESTS + (1 << 40);

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Selection {
    pub(super) session: Option<SessionId>,
    pub(super) item: Option<(String, u32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Waiting {
    Status,
    Configure,
    Disable,
    Hold,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Issue {
    Unsupported,
    Settings,
    Changed,
    Failed,
    Unsure,
}

pub(super) struct Sheet {
    pub(super) ticket: RequestId,
    pub(super) selection: Selection,
    pub(super) status: Option<PublicationStatus>,
    pub(super) issue: Option<Issue>,
    pub(super) held: bool,
    waiting: Option<(RequestId, Waiting)>,
    operation: String,
}

impl Sheet {
    pub(super) fn busy(&self) -> bool {
        self.waiting.is_some()
    }
    pub(super) fn can_hold(&self) -> bool {
        !self.busy()
            && !self.held
            && self.selection.session.is_some()
            && self.selection.item.is_some()
            && self
                .status
                .as_ref()
                .is_some_and(|s| s.has_token && s.url.is_some())
    }
}

pub(super) struct Publication {
    ids: Ids,
    pub(super) sheet: Option<Sheet>,
}

impl Default for Publication {
    fn default() -> Self {
        Self {
            ids: Ids::new(REQUESTS),
            sheet: None,
        }
    }
}

impl Publication {
    pub(super) fn open(&mut self, selection: Selection) -> PanelRequest {
        let request = self.ids.next();
        self.sheet = Some(Sheet {
            ticket: request,
            selection,
            status: None,
            issue: None,
            held: false,
            waiting: Some((request, Waiting::Status)),
            operation: format!("{}.{}", crate::outbox::view::operation_prefix(), request.0),
        });
        PanelRequest {
            request,
            op: PanelOp::Publication(PublicationRequest::Status),
        }
    }

    pub(super) fn matches(&self, ticket: RequestId, selection: Option<&Selection>) -> bool {
        self.sheet
            .as_ref()
            .is_some_and(|s| s.ticket == ticket && Some(&s.selection) == selection)
    }

    pub(super) fn hold(&mut self) -> Option<PanelRequest> {
        let sheet = self.sheet.as_ref().filter(|s| s.can_hold())?;
        let (id, version) = sheet.selection.item.clone()?;
        let call = PublicationRequest::Hold {
            session_id: sheet.selection.session.clone()?,
            id,
            version,
            operation_id: sheet.operation.clone(),
        };
        self.ask(call, Waiting::Hold)
    }

    pub(super) fn settings(&mut self, call: PublicationRequest) -> Option<PanelRequest> {
        let sheet = self.sheet.as_ref()?;
        let waiting = match call {
            PublicationRequest::Status => Waiting::Status,
            PublicationRequest::Configure { .. } if sheet.status.is_some() => Waiting::Configure,
            PublicationRequest::Disable
                if sheet.status.as_ref().is_some_and(|s| s.url.is_some()) =>
            {
                Waiting::Disable
            }
            _ => return None,
        };
        self.ask(call, waiting)
    }

    fn ask(&mut self, call: PublicationRequest, waiting: Waiting) -> Option<PanelRequest> {
        let sheet = self.sheet.as_mut().filter(|s| !s.busy() && !s.held)?;
        let request = self.ids.next();
        sheet.waiting = Some((request, waiting));
        sheet.issue = None;
        Some(PanelRequest {
            request,
            op: PanelOp::Publication(call),
        })
    }

    pub(super) fn answer(&mut self, id: RequestId, reply: Result<PanelReply, ActionError>) {
        let Some(s) = self.sheet.as_mut() else { return };
        let Some((request, waiting)) = s.waiting else {
            return;
        };
        if request != id {
            return;
        }
        s.waiting = None;
        let problem = match reply {
            Ok(PanelReply::Publication(PublicationReply::Settings(status)))
                if waiting != Waiting::Hold =>
            {
                s.status = Some(status);
                if waiting != Waiting::Status {
                    s.operation =
                        format!("{}.{}", crate::outbox::view::operation_prefix(), request.0);
                }
                return;
            }
            Ok(PanelReply::Publication(PublicationReply::Held(_))) if waiting == Waiting::Hold => {
                s.held = true;
                return;
            }
            Ok(PanelReply::TailRefused { refusal, .. }) => match refusal {
                TailRefusal::Unsupported => Issue::Unsupported,
                TailRefusal::BadRequest | TailRefusal::Conflict
                    if waiting == Waiting::Configure =>
                {
                    Issue::Settings
                }
                TailRefusal::Conflict | TailRefusal::NotFound => Issue::Changed,
                _ => Issue::Failed,
            },
            _ if waiting == Waiting::Hold => Issue::Unsure,
            _ => Issue::Failed,
        };
        if waiting != Waiting::Hold || problem == Issue::Unsupported || problem == Issue::Changed {
            s.status = None;
        }
        s.issue = Some(problem);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected(session: Option<&str>, version: u32) -> Selection {
        Selection {
            session: session.map(|s| SessionId(s.into())),
            item: Some(("report".into(), version)),
        }
    }
    fn answer_ready(model: &mut Publication, id: RequestId) {
        model.answer(
            id,
            Ok(PanelReply::Publication(PublicationReply::Settings(
                PublicationStatus {
                    url: Some("https://example.test/dav/".into()),
                    public_url: None,
                    has_token: true,
                },
            ))),
        );
    }

    #[test]
    fn hold_seals_the_selected_session_and_version_and_reuses_the_press_after_a_lost_answer() {
        let mut model = Publication::default();
        let ticket = model.open(selected(Some("session"), 2)).request;
        assert!(model.hold().is_none());
        answer_ready(&mut model, ticket);
        let ask = model.hold().unwrap();
        let PanelOp::Publication(PublicationRequest::Hold {
            session_id,
            id,
            version,
            operation_id,
        }) = ask.op
        else {
            panic!("expected hold")
        };
        assert_eq!(
            (session_id.as_str(), id.as_str(), version),
            ("session", "report", 2)
        );
        assert!(model.hold().is_none());
        model.answer(ask.request, Err(ActionError::Unavailable));
        assert!(model.sheet.as_ref().unwrap().issue == Some(Issue::Unsure));
        let retry = model.hold().unwrap();
        assert!(
            matches!(retry.op,PanelOp::Publication(PublicationRequest::Hold {operation_id:op,..}) if op==operation_id)
        );
        model.answer(
            retry.request,
            Ok(PanelReply::Publication(PublicationReply::Held(
                navak_ipc::PublicationHeld {
                    id: "pending".into(),
                    revision: 0,
                },
            ))),
        );
        assert!(model.sheet.as_ref().unwrap().held && model.hold().is_none());
    }

    #[test]
    fn settings_work_without_a_session_but_a_global_or_stale_version_cannot_be_held() {
        let mut model = Publication::default();
        let older = selected(Some("original"), 3);
        let first = model.open(older).request;
        answer_ready(&mut model, first);
        let held = model.hold().unwrap();
        let newer = selected(Some("current"), 1);
        assert!(!model.matches(first, Some(&newer)));
        let second = model.open(newer.clone()).request;
        assert!(!model.matches(first, Some(&newer)));
        model.answer(
            held.request,
            Ok(PanelReply::Publication(PublicationReply::Held(
                navak_ipc::PublicationHeld {
                    id: "old".into(),
                    revision: 0,
                },
            ))),
        );
        assert!(model.sheet.as_ref().unwrap().busy());
        answer_ready(&mut model, second);
        assert!(!model.sheet.as_ref().unwrap().held);
        for selection in [
            selected(None, 1),
            Selection {
                session: Some(SessionId("current".into())),
                item: None,
            },
        ] {
            let req = model.open(selection).request;
            answer_ready(&mut model, req);
            assert!(model.hold().is_none());
            assert!(model.settings(PublicationRequest::Disable).is_some());
        }
    }

    #[test]
    fn an_old_engine_or_failed_reconfiguration_cannot_leave_an_active_publish_button() {
        let mut model = Publication::default();
        let ask = model.open(selected(Some("current"), 1)).request;
        model.answer(
            ask,
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::Unsupported,
                message: String::new(),
            }),
        );
        assert!(model.sheet.as_ref().unwrap().issue == Some(Issue::Unsupported));
        assert!(model.hold().is_none());
        let ask = model.open(selected(Some("current"), 1)).request;
        answer_ready(&mut model, ask);
        let ask = model
            .settings(PublicationRequest::Configure {
                url: "https://example.test/new/".into(),
                public_url: None,
                token: None,
            })
            .unwrap();
        model.answer(
            ask.request,
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::BadRequest,
                message: "private input".into(),
            }),
        );
        assert!(model.sheet.as_ref().unwrap().issue == Some(Issue::Settings));
        assert!(model.hold().is_none());
        let refresh = model.settings(PublicationRequest::Status).unwrap();
        model.sheet = None;
        answer_ready(&mut model, refresh.request);
        assert!(model.sheet.is_none());
    }
}
