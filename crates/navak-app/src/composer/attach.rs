//! Files and pictures attached to the message, and the states each goes
//! through on its way to the engine (`attachments.put`, `docs/ipc.md`):
//! waiting, uploading, ready with the engine's id, or refused with a
//! reason. Only the states and the moves between them live here; reading
//! and uploading are the view's and the bridge's work.

/// The engine takes at most this many attachments with one message.
pub const MAX_ATTACHMENTS: usize = 20;

/// An attachment of this field; not the engine's id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AttachmentId(pub u64);

/// What kind of file it is, for the strip above the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentKind {
    /// A picture: the agent sees it.
    Image,
    /// Any other file: the agent reads it with its tools.
    File,
}

/// Why an attachment cannot go with the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Larger than the engine takes.
    TooLarge,
    /// A format that cannot be sent (a WebP from the clipboard, say).
    Unsupported,
    /// The file is gone.
    NotFound,
    /// The engine is older than attachments.
    EngineTooOld,
    /// Anything else; details are in the log.
    Failed,
    /// The upload stopped with the window; attach it again.
    Interrupted,
    /// Other uploads on their way hold too many bytes; attach it again once
    /// they are done.
    Busy,
}

/// Where an attachment is on its way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachmentStatus {
    /// Added, not sent yet.
    Waiting,
    /// Going to the engine; so many bytes are there.
    Uploading {
        /// Bytes the engine has.
        sent: u64,
    },
    /// The engine has it under this id.
    Ready {
        /// The id `sessions.send` names it by.
        engine_id: String,
    },
    /// It cannot go.
    Refused(Refusal),
}

/// One attachment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    /// Its id in this field.
    pub id: AttachmentId,
    /// File name as shown.
    pub name: String,
    /// Size in bytes.
    pub bytes: u64,
    /// Picture or file.
    pub kind: AttachmentKind,
    /// Where it is.
    pub status: AttachmentStatus,
}

/// A move an attachment's state does not allow.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TransitionError {
    /// No attachment with this id.
    #[error("no attachment {0:?}")]
    Unknown(AttachmentId),
    /// The move does not start from this state.
    #[error("attachment {id:?} cannot {step} while {from}")]
    Invalid {
        /// The attachment.
        id: AttachmentId,
        /// The move asked for.
        step: &'static str,
        /// The state it was in.
        from: &'static str,
    },
    /// The message already holds [`MAX_ATTACHMENTS`].
    #[error("at most {MAX_ATTACHMENTS} attachments go with one message")]
    Full,
}

impl AttachmentStatus {
    fn name(&self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Uploading { .. } => "uploading",
            Self::Ready { .. } => "ready",
            Self::Refused(_) => "refused",
        }
    }
}

/// The attachments of the message, in the order they were added.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attachments {
    items: Vec<Attachment>,
    next: u64,
}

impl Attachments {
    /// The attachments, in order.
    pub fn items(&self) -> &[Attachment] {
        &self.items
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Adds a waiting attachment.
    pub fn add(
        &mut self,
        name: impl Into<String>,
        bytes: u64,
        kind: AttachmentKind,
    ) -> Result<AttachmentId, TransitionError> {
        if self.items.len() >= MAX_ATTACHMENTS {
            return Err(TransitionError::Full);
        }
        self.next += 1;
        let id = AttachmentId(self.next);
        self.items.push(Attachment {
            id,
            name: name.into(),
            bytes,
            kind,
            status: AttachmentStatus::Waiting,
        });
        Ok(id)
    }

    /// Puts back attachments of a saved draft, as they were. Ids never go
    /// back: an upload answered late must not find a newer attachment under
    /// the id of the one it was for.
    pub(crate) fn restore(&mut self, items: Vec<Attachment>) {
        let highest = items.iter().map(|item| item.id.0).max().unwrap_or(0);
        self.next = self.next.max(highest);
        self.items = items;
    }

    /// The last id given out.
    pub(crate) fn last_id(&self) -> u64 {
        self.next
    }

    /// Goes on giving ids after `last`, as the field of another session did.
    pub(crate) fn continue_after(&mut self, last: u64) {
        self.next = self.next.max(last);
    }

    /// Takes off the attachments that went with a message under these
    /// engine ids; ones added since stay for the next message.
    pub(crate) fn remove_sent(&mut self, engine_ids: &[String]) {
        self.items.retain(|item| match &item.status {
            AttachmentStatus::Ready { engine_id } => !engine_ids.contains(engine_id),
            _ => true,
        });
    }

    /// Waiting → uploading.
    pub fn start(&mut self, id: AttachmentId) -> Result<(), TransitionError> {
        self.step(id, "start", |status| match status {
            AttachmentStatus::Waiting => Some(AttachmentStatus::Uploading { sent: 0 }),
            _ => None,
        })
    }

    /// Uploading: so many bytes are at the engine now. Never goes back,
    /// never past the size.
    pub fn progress(&mut self, id: AttachmentId, sent: u64) -> Result<(), TransitionError> {
        let bytes = self.get(id)?.bytes;
        self.step(id, "progress", |status| match status {
            AttachmentStatus::Uploading { sent: before } => Some(AttachmentStatus::Uploading {
                sent: sent.clamp(*before, bytes),
            }),
            _ => None,
        })
    }

    /// Uploading → ready under the engine's id.
    pub fn ready(
        &mut self,
        id: AttachmentId,
        engine_id: impl Into<String>,
    ) -> Result<(), TransitionError> {
        let engine_id = engine_id.into();
        self.step(id, "be ready", |status| match status {
            AttachmentStatus::Uploading { .. } => Some(AttachmentStatus::Ready { engine_id }),
            _ => None,
        })
    }

    /// Waiting or uploading → refused.
    pub fn refuse(&mut self, id: AttachmentId, why: Refusal) -> Result<(), TransitionError> {
        self.step(id, "be refused", |status| match status {
            AttachmentStatus::Waiting | AttachmentStatus::Uploading { .. } => {
                Some(AttachmentStatus::Refused(why))
            }
            _ => None,
        })
    }

    /// Refused → waiting, for another try.
    pub fn retry(&mut self, id: AttachmentId) -> Result<(), TransitionError> {
        self.step(id, "retry", |status| match status {
            AttachmentStatus::Refused(_) => Some(AttachmentStatus::Waiting),
            _ => None,
        })
    }

    /// The upload ended: ready under the engine's id, or refused. Taken
    /// from waiting as well, since a draft put back after a switch turns an
    /// upload under way into waiting while its answer is still to come.
    pub fn finish(
        &mut self,
        id: AttachmentId,
        outcome: Result<String, Refusal>,
    ) -> Result<(), TransitionError> {
        self.step(id, "finish", |status| match status {
            AttachmentStatus::Waiting | AttachmentStatus::Uploading { .. } => Some(match outcome {
                Ok(engine_id) => AttachmentStatus::Ready { engine_id },
                Err(why) => AttachmentStatus::Refused(why),
            }),
            _ => None,
        })
    }

    /// Puts in what became known once the file was read: its name, size
    /// and kind (a picture may have become a PNG).
    pub fn describe(
        &mut self,
        id: AttachmentId,
        name: String,
        bytes: u64,
        kind: AttachmentKind,
    ) -> Result<(), TransitionError> {
        let item = self
            .items
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or(TransitionError::Unknown(id))?;
        item.name = name;
        item.bytes = bytes;
        item.kind = kind;
        Ok(())
    }

    /// Takes an attachment off the message, whatever its state.
    pub fn remove(&mut self, id: AttachmentId) -> Result<Attachment, TransitionError> {
        let index = self
            .items
            .iter()
            .position(|item| item.id == id)
            .ok_or(TransitionError::Unknown(id))?;
        Ok(self.items.remove(index))
    }

    /// Takes every attachment off: the message went.
    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// The engine's ids of every attachment, if all are ready.
    pub fn ready_ids(&self) -> Option<Vec<String>> {
        self.items
            .iter()
            .map(|item| match &item.status {
                AttachmentStatus::Ready { engine_id } => Some(engine_id.clone()),
                _ => None,
            })
            .collect()
    }

    /// Whether any attachment was refused.
    pub fn any_refused(&self) -> bool {
        self.items
            .iter()
            .any(|item| matches!(item.status, AttachmentStatus::Refused(_)))
    }

    /// One attachment.
    pub fn get(&self, id: AttachmentId) -> Result<&Attachment, TransitionError> {
        self.items
            .iter()
            .find(|item| item.id == id)
            .ok_or(TransitionError::Unknown(id))
    }

    fn step(
        &mut self,
        id: AttachmentId,
        step: &'static str,
        next: impl FnOnce(&AttachmentStatus) -> Option<AttachmentStatus>,
    ) -> Result<(), TransitionError> {
        let item = self
            .items
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or(TransitionError::Unknown(id))?;
        match next(&item.status) {
            Some(status) => {
                item.status = status;
                Ok(())
            }
            None => Err(TransitionError::Invalid {
                id,
                step,
                from: item.status.name(),
            }),
        }
    }
}
