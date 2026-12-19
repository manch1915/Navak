use std::path::PathBuf;

/// Everything that can go wrong with an artifact.
#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    /// Permission to write expired before this transaction could begin.
    #[error("artifact write permission expired")]
    AccessDenied,
    /// The content of one version is larger than the store accepts.
    #[error("artifact content is {size} bytes, the limit is {limit}")]
    TooLarge {
        /// Size of the rejected content.
        size: usize,
        /// Configured limit.
        limit: usize,
    },
    /// The artifact already holds the maximum number of versions.
    #[error("artifact already has {limit} versions")]
    TooManyVersions {
        /// Configured limit.
        limit: u32,
    },
    /// No artifact with this id (or it is in the trash when a live one was asked for).
    #[error("artifact {0} not found")]
    NotFound(String),
    /// The artifact exists but has no such version.
    #[error("version {version} of artifact {id} not found")]
    VersionNotFound {
        /// Artifact id.
        id: String,
        /// Requested version number.
        version: u32,
    },
    /// The id does not have the shape the store hands out.
    #[error("invalid artifact id")]
    InvalidId,
    /// Only a Mermaid artifact can be exported as a diagram.
    #[error("the selected artifact is not a Mermaid diagram")]
    NotDiagram,
    /// The requested version is not a page or a text document.
    #[error("an HTML or Markdown document is required")]
    NotDocument,
    /// The title is empty or longer than allowed.
    #[error("artifact title is empty or too long")]
    InvalidTitle,
    /// The kind name is not one of the supported kinds.
    #[error("unknown artifact kind {0:?}")]
    UnknownKind(String),
    /// A stored blob no longer matches the hash it is filed under.
    #[error("stored content {0} does not match its hash")]
    Corrupt(String),
    /// The metadata index could not be read or written.
    #[error("artifact index error: {0}")]
    BadIndex(String),
    /// The export path was refused.
    #[error("export path rejected: {0}")]
    ExportPath(&'static str),
    /// The export target exists and overwriting was not asked for.
    #[error("file already exists: {}", .0.display())]
    Exists(PathBuf),
    /// The publish target was refused.
    #[error("publish target rejected: {0}")]
    PublishTarget(&'static str),
    /// Content handed to the sender is not the content the request was made for.
    #[error("content does not match the hash in the publish request")]
    HashMismatch,
    /// File system error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl From<rusqlite::Error> for ArtifactError {
    fn from(error: rusqlite::Error) -> Self {
        Self::BadIndex(error.to_string())
    }
}
