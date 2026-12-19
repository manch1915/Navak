//! Errors. None of them carries the content of a reply: only step names, indexes and digests.

use crate::UnixSeconds;
use crate::run::{Missing, Stage};
use crate::template::StepId;

/// A pipeline file that does not load.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TemplateError {
    /// Not valid TOML or not the expected shape.
    #[error("the pipeline file is not valid: {0}")]
    Syntax(String),
    /// A `version` this build does not read.
    #[error("pipeline file version {0} is not supported")]
    UnsupportedVersion(u32),
    /// The `name` is empty.
    #[error("the pipeline has no name")]
    NoName,
    /// A step id this build does not know.
    #[error("unknown step `{0}`")]
    UnknownStep(String),
    /// A step listed twice.
    #[error("step `{0}` is listed twice")]
    DuplicateStep(StepId),
    /// A step left out; steps are turned off with `required = false`, not removed.
    #[error("step `{0}` is missing")]
    MissingStep(StepId),
    /// Steps out of their fixed order.
    #[error("step `{0}` is out of order")]
    OutOfOrder(StepId),
    /// A step given to someone other than its fixed actor.
    #[error("step `{step}` belongs to the {expected}, not the {found}")]
    WrongActor {
        /// The step.
        step: StepId,
        /// Who the step belongs to.
        expected: crate::template::Actor,
        /// Who the file named.
        found: crate::template::Actor,
    },
    /// An attempt to turn off approval, the send or its check.
    #[error("step `{0}` cannot be turned off")]
    CannotDisable(StepId),
    /// A required agent step without a prompt: the agent would not know what to do.
    #[error("step `{0}` needs a prompt")]
    NoPrompt(StepId),
    /// A prompt longer than the limit.
    #[error("the prompt of step `{0}` is too long")]
    PromptTooLong(StepId),
    /// A window out of its range.
    #[error("`{field}` must be between {min} and {max}")]
    WindowOutOfRange {
        /// The field.
        field: &'static str,
        /// The smallest allowed value.
        min: u32,
        /// The largest allowed value.
        max: u32,
    },
}

/// A step of a reply that cannot be taken.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RunError {
    /// The draft or the edit lacks what the pipeline requires; the list says what to add.
    #[error("the reply is incomplete: {}", list(.0))]
    Incomplete(Vec<Missing>),
    /// Only the owner can take this step.
    #[error("only the owner can take step `{0}`")]
    NotOwner(StepId),
    /// Required steps before approval are not done.
    #[error("steps not done yet: {}", list(.0))]
    StepsMissing(Vec<StepId>),
    /// The owner approved a text other than the current one.
    #[error("the approved text is not the current one (approved {approved}, current {current})")]
    StaleText {
        /// The digest the owner saw.
        approved: crate::Digest,
        /// The digest of the current text.
        current: crate::Digest,
    },
    /// Sending was asked for without an approval of the current text.
    #[error("the current text is not approved")]
    NotApproved,
    /// The step does not fit the stage the reply is in.
    #[error("step `{step}` is not possible while the reply is {stage:?}")]
    WrongStage {
        /// The step asked for.
        step: StepId,
        /// Where the reply is.
        stage: Stage,
    },
    /// The same text to the same recipient over the same channel already went out within
    /// the duplicate window.
    #[error(
        "already sent at {first_at}; the same text to the same recipient is refused until {until}"
    )]
    Duplicate {
        /// When the first one was sent.
        first_at: UnixSeconds,
        /// When a repeat would be allowed.
        until: UnixSeconds,
    },
}

/// The input of `propose_reply` that cannot become a reply.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum InputError {
    /// Not the shape of the schema. The message names fields, never values.
    #[error("the input does not match the schema: {0}")]
    Malformed(String),
    /// The shape is right but the pipeline needs more.
    #[error(transparent)]
    Run(#[from] RunError),
}

fn list<T: std::fmt::Display>(items: &[T]) -> String {
    items
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}
