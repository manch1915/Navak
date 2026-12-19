//! Artifacts: pages, documents and diagrams an agent produces during a session.
//!
//! The crate owns everything about an artifact that does not need a window or a browser:
//!
//! - [`ArtifactStore`] keeps every version as a full copy addressed by SHA-256, so identical
//!   versions share one blob and any version is read without replaying patches;
//! - [`diff_sources`] compares two versions line by line;
//! - [`render_page`] turns a version into a self-contained HTML document whose first `<head>`
//!   element is a strict Content Security Policy, plus the response headers that repeat it;
//! - [`export_file`] writes a version into a folder the owner picked, without leaving it;
//! - [`PublishRequest`] describes a publication for the outbox queue. Sending is not done here.

#![warn(missing_docs)]

mod diff;
mod error;
mod export;
mod kind;
mod markdown;
mod publish;
pub mod recording;
mod render;
mod store;

pub use diff::{DiffLine, LineChange, VersionDiff, diff_sources, unified_diff};
pub use error::ArtifactError;
pub use export::{ExportFormat, export_file};
pub use kind::ArtifactKind;
pub use markdown::markdown_to_html;
pub use publish::{PUBLISH_ACTION, PublicationReview, PublishRequest, PublishTarget};
pub use render::{
    ARTIFACT_HOST_SUFFIX, LIB_HOST, RenderedPage, content_security_policy, render_page,
};
pub use store::{ArtifactMeta, ArtifactStore, ArtifactSummary, DisplayPage, Limits, VersionInfo};

/// Result type of this crate.
pub type Result<T> = std::result::Result<T, ArtifactError>;
