use serde::{Deserialize, Serialize};

use crate::ArtifactError;

/// What an artifact is, which decides how it is shown and exported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArtifactKind {
    /// A full HTML page, shown as is under a strict policy.
    Html,
    /// A Markdown document, rendered to HTML by the engine with raw HTML escaped.
    Markdown,
    /// A Mermaid diagram, drawn by a local copy of Mermaid served from the library host.
    Mermaid,
}

impl ArtifactKind {
    /// Stable name used in the index, IPC and tool arguments.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Markdown => "markdown",
            Self::Mermaid => "mermaid",
        }
    }

    /// Parses the stable name; also accepts the short forms agents tend to send.
    pub fn parse(name: &str) -> Result<Self, ArtifactError> {
        match name.trim().to_ascii_lowercase().as_str() {
            "html" | "htm" => Ok(Self::Html),
            "markdown" | "md" => Ok(Self::Markdown),
            "mermaid" | "mmd" => Ok(Self::Mermaid),
            _ => Err(ArtifactError::UnknownKind(name.chars().take(32).collect())),
        }
    }

    /// File extension for exporting the source.
    pub fn source_extension(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Markdown => "md",
            Self::Mermaid => "mmd",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for kind in [
            ArtifactKind::Html,
            ArtifactKind::Markdown,
            ArtifactKind::Mermaid,
        ] {
            assert_eq!(ArtifactKind::parse(kind.as_str()).ok(), Some(kind));
        }
        assert_eq!(
            ArtifactKind::parse(" MD ").ok(),
            Some(ArtifactKind::Markdown)
        );
        assert!(matches!(
            ArtifactKind::parse("react"),
            Err(ArtifactError::UnknownKind(_))
        ));
    }
}
