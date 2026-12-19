//! Actions the window asks the engine to take on one session, and what can
//! come of them. Plain data and the mapping of engine errors; the calls
//! themselves run in [`super::link`].

use navak_core::model::{DeliveryMode, SessionId};
use navak_ipc::{Client, ClientError, CommandList, ErrorCode};

/// Identifies one action, so its outcome finds the place that asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(pub u64);

/// A change to one session, as the user asked for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionAction {
    /// `sessions.pin`: pin (`true`) or unpin.
    Pin(bool),
    /// `sessions.archive`: into the archive (`true`) or back.
    Archive(bool),
    /// `sessions.rename`: the user's own title, or `None` for the automatic one.
    Rename(Option<String>),
    /// `sessions.mark_read`: the user has seen what the session waits with.
    MarkRead,
    /// `sessions.send`: a message from the message field. Answered once the
    /// engine has queued it; the feed shows it when the agent takes it.
    Send(Message),
    /// `commands.list`: the commands and skills for the `/` menu. Changes
    /// nothing; the list comes back as [`super::Update::Commands`].
    ListCommands,
    /// `attachments.put`: a file for a later message; the stored attachment
    /// comes back as [`super::Update::Attachment`].
    Upload(Upload),
    /// `attachments.delete`: an attachment taken off the message.
    DeleteAttachment(String),
    /// `requests.answer`: the user's answer to a request of the session's
    /// agent. Answered once the engine has taken it (the request is then
    /// closed) or refused it.
    Answer(Box<Answer>),
    /// `requests.input` (protocol 1.13): the whole input of a waiting
    /// request whose announcement left it out. Changes nothing; the input
    /// comes back as [`super::Update::RequestInput`], a failure as
    /// [`super::Update::ActionDone`].
    RequestInput(navak_core::request::RequestId),
}

/// A file for `attachments.put`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upload {
    /// The name the engine keeps.
    pub name: String,
    /// An absolute path the engine copies, or the bytes themselves.
    pub source: UploadSource,
}

/// Where the bytes of an upload come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadSource {
    /// The engine copies the file at this absolute path.
    Path(String),
    /// The bytes, sent in pieces of at most `MAX_ATTACHMENT_PIECE_BYTES`.
    Bytes(std::sync::Arc<[u8]>),
}

/// An answer for `requests.answer`.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// The request answered.
    pub request: navak_core::request::RequestId,
    /// The answer.
    pub answer: navak_core::request::RequestAnswer,
    /// Also keep a tool rule for calls like this one, in this scope
    /// (protocol 1.27). The engine refuses a request no narrow rule covers,
    /// and the request stays open.
    pub remember: Option<navak_ipc::RememberScope>,
}

// Every field compares exactly (JSON values included); `RequestAnswer`
// only lacks the derive.
impl Eq for Answer {}

/// A message for `sessions.send`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// The text; may be empty when attachments go.
    pub text: String,
    /// After the running turn or into it.
    pub delivery: DeliveryMode,
    /// The engine's ids of attachments.
    pub attachments: Vec<String>,
    /// Native elements selected for this message, in draft order.
    pub picks: Vec<navak_ipc::PreviewPickedElement>,
    /// The field's own id of the message (protocol 1.12): a repeat under the
    /// same id is queued once. `None` sends the way an older engine takes it.
    pub client_id: Option<String>,
    /// Another attempt of a message whose earlier attempt under the same id
    /// may have been queued: it must never go without its id.
    pub repeat: bool,
}

/// Request ids of the message field start here, far above the panel's,
/// so an answer finds its way back without a table of who asked.
pub const MESSAGE_REQUESTS: u64 = 1 << 62;

/// Request ids of answers to agents' requests start here, between the
/// panel's and the message field's.
pub const ANSWER_REQUESTS: u64 = 1 << 61;

impl SessionAction {
    /// The engine method the action calls.
    pub fn method(&self) -> &'static str {
        match self {
            Self::Pin(_) => "sessions.pin",
            Self::Archive(_) => "sessions.archive",
            Self::Rename(_) => "sessions.rename",
            Self::MarkRead => "sessions.mark_read",
            Self::Send(message) if !message.picks.is_empty() => "sessions.send_picked",
            Self::Send(_) => "sessions.send",
            Self::ListCommands => "commands.list",
            Self::Upload(_) => "attachments.put",
            Self::DeleteAttachment(_) => "attachments.delete",
            Self::Answer(_) => "requests.answer",
            Self::RequestInput(_) => "requests.input",
        }
    }
}

/// One action for the bridge to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionRequest {
    /// Matches the outcome to the request.
    pub request: RequestId,
    /// The session to change.
    pub session: SessionId,
    /// What to do with it.
    pub action: SessionAction,
}

/// Why an action was not done, in terms the window can say in a sentence.
/// The engine's own text goes to the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionError {
    /// The session is busy (`conflict`): starting, running a turn, or
    /// holding queued messages. Archiving waits for the turn to end.
    Busy,
    /// The session no longer exists (`not_found`).
    NotFound,
    /// The engine refused the request itself (`bad_request`, or a method an
    /// older engine does not know).
    Rejected,
    /// No working connection: the engine is not running, is stopping, or the
    /// link broke before the answer came.
    Unavailable,
    /// Anything else; details are in the log.
    Failed,
    /// The request went out and no answer came (the link broke or the call
    /// timed out): the engine may have done it. Only messages are told
    /// apart so; for the panel's actions this is [`Self::Unavailable`].
    Unknown,
    /// The request is too large to send; nothing went out.
    TooLarge,
    /// A message under its own id went out and no answer came: repeating it
    /// under the same id cannot queue it twice (protocol 1.12).
    Lost,
    /// The engine already holds another message under this message's id.
    IdTaken,
    /// The engine cannot send native page selections.
    PickUnsupported,
    /// The selected elements no longer have a live native gesture.
    PickExpired,
}

impl ActionError {
    /// Classifies a failed call of `action`. A message whose answer was
    /// lost is [`Self::Unknown`], not [`Self::Unavailable`]: sending it again
    /// could queue it twice.
    pub fn of(action: &SessionAction, error: &ClientError) -> Self {
        match (action, error) {
            (_, ClientError::Frame(_)) => Self::TooLarge,
            (
                SessionAction::Send(_) | SessionAction::Answer(_),
                ClientError::Disconnected | ClientError::Timeout { .. },
            ) => Self::Unknown,
            _ => Self::from_error(error),
        }
    }

    /// Classifies a failed call of `action` sent the way [`perform`] says:
    /// a message that went under its own id ([`Performed::repeatable`]) and
    /// lost its answer is [`Self::Lost`], safe to repeat; a `conflict` over
    /// its id is [`Self::IdTaken`].
    pub fn of_performed(action: &SessionAction, error: &ClientError, repeatable: bool) -> Self {
        if matches!(action, SessionAction::RequestInput(_)) {
            return Self::of_input_read(error);
        }
        if matches!(action, SessionAction::Upload(_))
            && let ClientError::Rpc(refused) = error
            && refused.code == ErrorCode::TooLarge
        {
            return Self::TooLarge;
        }
        if matches!(action, SessionAction::Send(message) if !message.picks.is_empty()) {
            if send_once_unknown(error)
                || matches!(error, ClientError::Rpc(r) if r.code == ErrorCode::UnknownMethod)
            {
                return Self::PickUnsupported;
            }
            if matches!(error, ClientError::Rpc(r) if r.code == ErrorCode::Conflict
                && r.message.starts_with("preview selection expired"))
            {
                return Self::PickExpired;
            }
        }
        if !repeatable || !matches!(action, SessionAction::Send(_)) {
            return Self::of(action, error);
        }
        match error {
            ClientError::Disconnected | ClientError::Timeout { .. } => Self::Lost,
            // Only a repeat comes back so: the engine cannot recognise its id,
            // so whether the first attempt is queued stays unknown.
            error if send_once_unknown(error) => Self::Unknown,
            // The engine names the id when that is the conflict; a busy
            // session is the other one.
            ClientError::Rpc(refused)
                if refused.code == ErrorCode::Conflict
                    && refused.message.contains("client message id") =>
            {
                Self::IdTaken
            }
            _ => Self::of(action, error),
        }
    }

    /// Classifies a failed `requests.input`: the card says which of these it
    /// was, since each leaves the user only refusing for another reason.
    fn of_input_read(error: &ClientError) -> Self {
        match error {
            ClientError::Rpc(refused) if refused.code == ErrorCode::TooLarge => Self::TooLarge,
            ClientError::Frame(_) => Self::TooLarge,
            // The client's own check: an engine before 1.13 is never asked.
            ClientError::UnsupportedVersion { .. } => Self::Rejected,
            ClientError::Rpc(refused) if refused.code == ErrorCode::UnsupportedVersion => {
                Self::Rejected
            }
            other => Self::from_error(other),
        }
    }

    /// Whether the call failed on this side, before anything went out: the
    /// connection itself is fine.
    pub fn is_local(error: &ClientError) -> bool {
        matches!(error, ClientError::Frame(_))
    }

    /// Whether a failed `action` leaves the connection as it was: it failed
    /// before anything went out, or the engine answered it with an error.
    /// An input read refused for the engine's version is such a failure:
    /// the client checks the version itself and sends nothing.
    pub(super) fn keeps_link(action: &SessionAction, error: &ClientError) -> bool {
        Self::is_local(error)
            || matches!(error, ClientError::Rpc(_))
            || ((matches!(action, SessionAction::RequestInput(_))
                || matches!(action, SessionAction::Send(message) if !message.picks.is_empty()))
                && matches!(error, ClientError::UnsupportedVersion { .. }))
    }

    /// Classifies a failed call. The error itself is logged by the caller.
    pub fn from_error(error: &ClientError) -> Self {
        match error {
            ClientError::Rpc(refused) => match refused.code {
                ErrorCode::Conflict => Self::Busy,
                ErrorCode::NotFound => Self::NotFound,
                ErrorCode::BadRequest | ErrorCode::UnknownMethod => Self::Rejected,
                ErrorCode::Unavailable => Self::Unavailable,
                _ => Self::Failed,
            },
            ClientError::EngineNotRunning { .. }
            | ClientError::Busy { .. }
            | ClientError::Connect { .. }
            | ClientError::Disconnected
            | ClientError::Timeout { .. } => Self::Unavailable,
            _ => Self::Failed,
        }
    }
}

/// What came of one action on the connection.
#[derive(Debug)]
pub(super) struct Performed {
    /// The engine's answer.
    pub result: Result<Done, ClientError>,
    /// The message went under its own id, so a repeat is safe.
    pub repeatable: bool,
}

/// A successful answer.
#[derive(Debug)]
pub(super) enum Done {
    /// Nothing to pass on but the success.
    Plain,
    /// The engine queued the message, or recognised a repeat of it.
    Sent {
        /// A repeat: nothing new was queued.
        already_accepted: bool,
    },
    /// The list of `commands.list`.
    Commands(Box<CommandList>),
    /// The engine stored the upload.
    Attachment(Box<navak_core::model::Attachment>),
    /// The whole input of a request (`requests.input`).
    RequestInput(Box<navak_ipc::RequestInput>),
}

/// Uploads one file: by path in one call, or bytes in pieces.
async fn put(
    client: &Client,
    session: SessionId,
    upload: &Upload,
) -> Result<navak_core::model::Attachment, ClientError> {
    use base64::Engine as _;
    use navak_ipc::{MAX_ATTACHMENT_PIECE_BYTES, PutAttachment};
    let bytes = match &upload.source {
        UploadSource::Path(path) => {
            return client
                .put_attachment(PutAttachment {
                    session_id: session,
                    path: Some(path.clone()),
                    name: Some(upload.name.clone()),
                    data: None,
                    upload: None,
                    offset: 0,
                    last: true,
                })
                .await;
        }
        UploadSource::Bytes(bytes) => bytes,
    };
    let mut pieces = bytes.chunks(MAX_ATTACHMENT_PIECE_BYTES).peekable();
    let mut offset = 0u64;
    let mut stored: Option<navak_core::model::Attachment> = None;
    // An empty file is one empty piece.
    let first: &[u8] = &[];
    let mut piece = pieces.next().unwrap_or(first);
    loop {
        let last = pieces.peek().is_none();
        let attachment = client
            .put_attachment(PutAttachment {
                session_id: session.clone(),
                path: None,
                name: stored.is_none().then(|| upload.name.clone()),
                data: Some(base64::engine::general_purpose::STANDARD.encode(piece)),
                upload: stored.as_ref().map(|s| s.id.clone()),
                offset,
                last,
            })
            .await?;
        offset += piece.len() as u64;
        stored = Some(attachment);
        match pieces.next() {
            Some(next) => piece = next,
            None => break,
        }
    }
    stored.ok_or(ClientError::Disconnected)
}

/// Whether `error` says the engine does not know the repeatable send: the
/// client's own check, or an engine that refuses the parameter itself.
fn send_once_unknown(error: &ClientError) -> bool {
    match error {
        ClientError::UnsupportedVersion { .. } => true,
        ClientError::Rpc(refused) => refused.code == ErrorCode::UnsupportedVersion,
        _ => false,
    }
}

/// Runs one action on `client`. A message with its own id goes by
/// `send_once`; an engine older than protocol 1.12 is told before anything
/// is sent, and a first attempt then goes the way that engine takes it. A
/// repeat ([`Message::repeat`]) never does: it comes back as an unknown
/// outcome.
pub(super) async fn perform(client: &Client, request: &ActionRequest) -> Performed {
    let id = request.session.clone();
    let plain = |result: Result<(), ClientError>| Performed {
        result: result.map(|()| Done::Plain),
        repeatable: false,
    };
    match &request.action {
        SessionAction::Pin(pinned) => plain(client.pin_session(id, *pinned).await.map(drop)),
        SessionAction::Archive(archived) => {
            plain(client.archive_session(id, *archived).await.map(drop))
        }
        SessionAction::Rename(title) => {
            plain(client.rename_session(id, title.clone()).await.map(drop))
        }
        SessionAction::MarkRead => plain(client.mark_read(id).await.map(drop)),
        SessionAction::Upload(upload) => Performed {
            result: put(client, id, upload)
                .await
                .map(|stored| Done::Attachment(Box::new(stored))),
            repeatable: false,
        },
        SessionAction::DeleteAttachment(attachment) => plain(
            client
                .delete_attachment(id, attachment.clone())
                .await
                .map(drop),
        ),
        SessionAction::ListCommands => Performed {
            result: client
                .commands(id)
                .await
                .map(|list| Done::Commands(Box::new(list))),
            repeatable: false,
        },
        SessionAction::Send(message) if !message.picks.is_empty() => Performed {
            result: client
                .send_picked(
                    navak_ipc::SendMessage {
                        id,
                        text: message.text.clone(),
                        steer: message.delivery.is_steer(),
                        delivery: Some(message.delivery),
                        attachments: message.attachments.clone(),
                        client_message_id: message.client_id.clone(),
                        comments: Vec::new(),
                    },
                    message.picks.clone(),
                )
                .await
                .map(|sent| Done::Sent {
                    already_accepted: sent.already_accepted,
                }),
            repeatable: true,
        },
        SessionAction::Send(message) => {
            if let Some(client_id) = &message.client_id {
                let once = client
                    .send_once(
                        id.clone(),
                        message.text.clone(),
                        message.delivery,
                        message.attachments.clone(),
                        client_id.clone(),
                    )
                    .await;
                match once {
                    // A repeat must not go without its id: the first attempt
                    // may be queued, and this engine would queue it again.
                    Err(error) if send_once_unknown(&error) && message.repeat => {
                        return Performed {
                            result: Err(error),
                            repeatable: true,
                        };
                    }
                    Err(error) if send_once_unknown(&error) => {
                        tracing::debug!("the engine has no repeatable send; sending the old way");
                    }
                    result => {
                        return Performed {
                            result: result.map(|sent| Done::Sent {
                                already_accepted: sent.already_accepted,
                            }),
                            repeatable: true,
                        };
                    }
                }
            }
            Performed {
                result: client
                    .send_as(
                        id,
                        message.text.clone(),
                        message.delivery,
                        message.attachments.clone(),
                    )
                    .await
                    .map(|_| Done::Sent {
                        already_accepted: false,
                    }),
                repeatable: false,
            }
        }
        SessionAction::Answer(answer) => plain(match answer.remember {
            Some(scope) => {
                client
                    .answer_request_remembering(
                        answer.request.clone(),
                        answer.answer.clone(),
                        scope,
                    )
                    .await
            }
            None => {
                client
                    .answer_request(answer.request.clone(), answer.answer.clone())
                    .await
            }
        }),
        SessionAction::RequestInput(request) => Performed {
            result: client
                .request_input(request.clone())
                .await
                .map(|input| Done::RequestInput(Box::new(input))),
            repeatable: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use navak_ipc::RpcError;

    use super::*;

    #[test]
    fn engine_refusals_map_to_what_the_user_can_act_on() {
        let refused = |code| ClientError::Rpc(RpcError::new(code, "raw engine text"));
        assert_eq!(
            ActionError::from_error(&refused(ErrorCode::Conflict)),
            ActionError::Busy
        );
        assert_eq!(
            ActionError::from_error(&refused(ErrorCode::NotFound)),
            ActionError::NotFound
        );
        assert_eq!(
            ActionError::from_error(&refused(ErrorCode::BadRequest)),
            ActionError::Rejected
        );
        assert_eq!(
            ActionError::from_error(&refused(ErrorCode::UnknownMethod)),
            ActionError::Rejected
        );
        assert_eq!(
            ActionError::from_error(&refused(ErrorCode::Unavailable)),
            ActionError::Unavailable
        );
        assert_eq!(
            ActionError::from_error(&refused(ErrorCode::Internal)),
            ActionError::Failed
        );
        assert_eq!(
            ActionError::from_error(&ClientError::Disconnected),
            ActionError::Unavailable
        );
    }

    #[test]
    fn a_send_whose_answer_was_lost_is_not_called_not_sent() {
        let lost = [
            ClientError::Disconnected,
            ClientError::Timeout {
                method: "sessions.send",
                timeout: std::time::Duration::from_secs(30),
            },
        ];
        for error in lost {
            assert_eq!(
                ActionError::of(&SessionAction::Pin(true), &error),
                ActionError::Unavailable,
                "the panel's actions keep their meaning"
            );
            let send = SessionAction::Send(Message {
                text: "x".to_owned(),
                delivery: DeliveryMode::AfterTurn,
                attachments: Vec::new(),
                picks: Vec::new(),
                client_id: None,
                repeat: false,
            });
            assert_ne!(
                ActionError::of(&send, &error),
                ActionError::Unavailable,
                "{error}: the engine may have queued the message, yet the field says it did not go"
            );
        }
    }

    #[test]
    fn a_lost_answer_is_unknown_and_a_conflict_is_busy() {
        let answer = SessionAction::Answer(Box::new(Answer {
            request: navak_core::request::RequestId("r".to_owned()),
            answer: navak_core::request::RequestAnswer::new(
                navak_core::request::RequestDecision::AllowOnce,
            ),
            remember: None,
        }));
        assert_eq!(answer.method(), "requests.answer");
        assert_eq!(
            ActionError::of(&answer, &ClientError::Disconnected),
            ActionError::Unknown,
            "the engine may have taken it: never offer to answer again on a guess"
        );
        assert_eq!(
            ActionError::of(
                &answer,
                &ClientError::Rpc(RpcError::new(ErrorCode::Conflict, "closed"))
            ),
            ActionError::Busy
        );
    }

    #[test]
    fn a_failed_input_read_says_why_and_keeps_the_link_when_nothing_broke() {
        let read = SessionAction::RequestInput(navak_core::request::RequestId("r".to_owned()));
        assert_eq!(read.method(), "requests.input");
        let old = ClientError::UnsupportedVersion {
            message: "requests.input needs 1.13".to_owned(),
        };
        let cases = [
            (
                ClientError::Rpc(RpcError::new(ErrorCode::TooLarge, "can only be refused")),
                ActionError::TooLarge,
                true,
            ),
            (old, ActionError::Rejected, true),
            (
                ClientError::Rpc(RpcError::new(ErrorCode::NotFound, "closed")),
                ActionError::NotFound,
                true,
            ),
            (ClientError::Disconnected, ActionError::Unavailable, false),
        ];
        for (error, want, keeps) in cases {
            assert_eq!(
                ActionError::of_performed(&read, &error, false),
                want,
                "{error}"
            );
            assert_eq!(ActionError::keeps_link(&read, &error), keeps, "{error}");
        }
        assert!(
            !ActionError::keeps_link(
                &SessionAction::Pin(true),
                &ClientError::UnsupportedVersion {
                    message: "x".to_owned()
                }
            ),
            "other actions keep their old handling"
        );
    }

    #[test]
    fn every_action_names_its_method() {
        assert_eq!(SessionAction::Pin(true).method(), "sessions.pin");
        assert_eq!(SessionAction::Archive(false).method(), "sessions.archive");
        assert_eq!(SessionAction::Rename(None).method(), "sessions.rename");
        assert_eq!(SessionAction::MarkRead.method(), "sessions.mark_read");
        let message = Message {
            text: "привет".to_owned(),
            delivery: DeliveryMode::AfterTurn,
            attachments: Vec::new(),
            picks: Vec::new(),
            client_id: None,
            repeat: false,
        };
        assert_eq!(SessionAction::Send(message).method(), "sessions.send");
        assert_eq!(SessionAction::ListCommands.method(), "commands.list");
    }

    #[test]
    fn expired_and_unsupported_picks_keep_the_link_and_report_what_to_change() {
        let action = SessionAction::Send(Message {
            text: "look".into(),
            delivery: DeliveryMode::AfterTurn,
            attachments: Vec::new(),
            picks: serde_json::from_value(serde_json::json!([{"tag":"main","selector":":root"}]))
                .unwrap(),
            client_id: Some("op".into()),
            repeat: true,
        });
        for (error, kind) in [
            (
                ClientError::UnsupportedVersion {
                    message: "1.59".into(),
                },
                ActionError::PickUnsupported,
            ),
            (
                ClientError::Rpc(RpcError::conflict(
                    "preview selection expired. Remove or pick the element again",
                )),
                ActionError::PickExpired,
            ),
        ] {
            assert_eq!(ActionError::of_performed(&action, &error, true), kind);
            assert!(ActionError::keeps_link(&action, &error));
        }
    }

    #[test]
    fn a_lost_answer_of_a_message_under_its_own_id_is_safe_to_repeat() {
        let send = SessionAction::Send(Message {
            text: "x".to_owned(),
            delivery: DeliveryMode::AfterTurn,
            attachments: Vec::new(),
            picks: Vec::new(),
            client_id: Some("id-1".to_owned()),
            repeat: false,
        });
        assert_eq!(
            ActionError::of_performed(&send, &ClientError::Disconnected, true),
            ActionError::Lost
        );
        assert_eq!(
            ActionError::of_performed(&send, &ClientError::Disconnected, false),
            ActionError::Unknown,
            "an engine without repeatable sends would queue a repeat again"
        );
        let taken = ClientError::Rpc(RpcError::new(
            ErrorCode::Conflict,
            "client message id id-1 already names another message of this session (other text or attachments)",
        ));
        assert_eq!(
            ActionError::of_performed(&send, &taken, true),
            ActionError::IdTaken
        );
        let busy = ClientError::Rpc(RpcError::new(ErrorCode::Conflict, "session is busy"));
        assert_eq!(
            ActionError::of_performed(&send, &busy, true),
            ActionError::Busy
        );
        assert_eq!(
            ActionError::of_performed(&SessionAction::Pin(true), &ClientError::Disconnected, true),
            ActionError::Unavailable
        );
    }

    #[test]
    fn an_engine_without_repeatable_sends_is_told_both_ways() {
        assert!(send_once_unknown(&ClientError::UnsupportedVersion {
            message: "1.11".to_owned()
        }));
        assert!(send_once_unknown(&ClientError::Rpc(RpcError::new(
            ErrorCode::UnsupportedVersion,
            "old"
        ))));
        assert!(!send_once_unknown(&ClientError::Disconnected));
    }
}
