//! Error types for turboedit

use std::path::PathBuf;
use thiserror::Error;

/// Main error type for turboedit operations
#[derive(Error, Debug)]
pub enum Error {
    /// I/O error
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Parse error (for SEARCH/REPLACE blocks)
    #[error("Parse error: {reason}")]
    ParseError { reason: String },

    /// Path traversal attempt detected
    #[error("Path traversal detected: {0:?}")]
    PathTraversal(PathBuf),

    /// File not found
    #[error("File not found: {0:?}")]
    FileNotFound(PathBuf),

    /// Hash mismatch (conflict detected)
    #[error("Hash mismatch: expected {expected}, got {actual}")]
    HashMismatch { expected: String, actual: String },

    /// Search text not found
    #[error("Search text not found: {0}")]
    SearchNotFound(String),

    /// Ambiguous match - search text appears multiple times
    #[error(
        "Ambiguous match: search text appears {count} times at positions {positions:?}. Provide more context to make the match unique."
    )]
    AmbiguousMatch { count: usize, positions: Vec<usize> },

    /// Snapshot not found
    #[error("Snapshot not found: {0}")]
    SnapshotNotFound(String),

    /// Invalid input
    #[error("Invalid input: {message}")]
    InvalidInput { message: String },

    /// Access denied by the active workspace profile.
    #[error("Permission denied: {0}")]
    PermissionDenied(&'static str),

    /// Generic error
    #[error("{0}")]
    Other(String),

    /// Opaque error from an outer protocol layer (e.g. an MCP control-flow
    /// signal). Callers that understand the concrete type can downcast it;
    /// everyone else sees the display text.
    #[error("{0}")]
    External(Box<dyn std::error::Error + Send + Sync>),
}

impl Error {
    /// Create a path traversal error
    pub fn path_traversal(path: PathBuf) -> Self {
        Self::PathTraversal(path)
    }

    /// Create a file not found error
    pub fn file_not_found(path: PathBuf) -> Self {
        Self::FileNotFound(path)
    }

    /// Create an I/O error
    pub fn io(err: std::io::Error) -> Self {
        Self::Io(err)
    }

    /// Create a hash mismatch error
    pub fn hash_mismatch(expected: String, actual: String) -> Self {
        Self::HashMismatch { expected, actual }
    }

    /// Return a stable, machine-readable error code for this error variant.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "IO_ERROR",
            Self::ParseError { .. } => "PARSE_ERROR",
            Self::PathTraversal(_) => "PATH_TRAVERSAL",
            Self::FileNotFound(_) => "FILE_NOT_FOUND",
            Self::HashMismatch { .. } => "HASH_MISMATCH",
            Self::SearchNotFound(_) => "SEARCH_NOT_FOUND",
            Self::AmbiguousMatch { .. } => "AMBIGUOUS_MATCH",
            Self::SnapshotNotFound(_) => "SNAPSHOT_NOT_FOUND",
            Self::InvalidInput { .. } => "INVALID_INPUT",
            Self::PermissionDenied(_) => "PERMISSION_DENIED",
            Self::Other(_) => "INTERNAL_ERROR",
            Self::External(_) => "EXTERNAL_ERROR",
        }
    }

    /// Return `true` for errors attributable to client input or policy rather
    /// than internal or I/O failures.
    pub fn is_client_error(&self) -> bool {
        matches!(
            self,
            Self::ParseError { .. }
                | Self::InvalidInput { .. }
                | Self::SearchNotFound(_)
                | Self::AmbiguousMatch { .. }
                | Self::HashMismatch { .. }
                | Self::PathTraversal(_)
                | Self::FileNotFound(_)
                | Self::SnapshotNotFound(_)
                | Self::PermissionDenied(_)
        )
    }
}

/// Result type alias
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_codes_and_classification() {
        let cases: Vec<(Error, &str, bool)> = vec![
            (Error::io(std::io::Error::other("boom")), "IO_ERROR", false),
            (
                Error::ParseError {
                    reason: "bad".into(),
                },
                "PARSE_ERROR",
                true,
            ),
            (Error::path_traversal("..".into()), "PATH_TRAVERSAL", true),
            (
                Error::file_not_found("missing".into()),
                "FILE_NOT_FOUND",
                true,
            ),
            (
                Error::hash_mismatch("a".into(), "b".into()),
                "HASH_MISMATCH",
                true,
            ),
            (Error::SearchNotFound("x".into()), "SEARCH_NOT_FOUND", true),
            (
                Error::AmbiguousMatch {
                    count: 2,
                    positions: vec![0, 5],
                },
                "AMBIGUOUS_MATCH",
                true,
            ),
            (
                Error::SnapshotNotFound("s".into()),
                "SNAPSHOT_NOT_FOUND",
                true,
            ),
            (
                Error::InvalidInput {
                    message: "bad".into(),
                },
                "INVALID_INPUT",
                true,
            ),
            (Error::PermissionDenied("denied"), "PERMISSION_DENIED", true),
            (Error::Other("oops".into()), "INTERNAL_ERROR", false),
            (
                Error::External(Box::new(std::io::Error::other("ext"))),
                "EXTERNAL_ERROR",
                false,
            ),
        ];

        for (err, expected_code, expected_client) in cases {
            assert_eq!(err.code(), expected_code);
            assert_eq!(err.is_client_error(), expected_client, "{expected_code}");
        }
    }
}
