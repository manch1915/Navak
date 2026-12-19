//! Bounded project catalog for the Linux diagnostic endpoint.

use navak_core::model::{Project, ProjectId};
use serde::{Deserialize, Serialize};

/// First protocol minor that supports the Linux project page.
pub const PROJECTS_PAGE_MINOR: u32 = 75;
/// Maximum number of rows requested from the catalog in one page.
pub const MAX_PROJECT_PAGE_ROWS: u32 = 128;

/// Continue after this project within the upper ID established by the first page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPageCursor {
    /// Last project returned.
    pub after: ProjectId,
    /// Highest project ID considered by this traversal, inclusive.
    pub through: ProjectId,
}

/// Parameters of `projects.page`. Omit the cursor to begin a new traversal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPageRequest {
    /// Maximum rows, from one through [`MAX_PROJECT_PAGE_ROWS`].
    pub limit: u32,
    /// Continuation supplied by the previous reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<ProjectPageCursor>,
}

/// Raw project names in ascending ID order. Qualify duplicate names after assembling all pages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPage {
    /// Projects with at least one session, including archived sessions.
    pub projects: Vec<Project>,
    /// The next page within the same ID range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<ProjectPageCursor>,
}
