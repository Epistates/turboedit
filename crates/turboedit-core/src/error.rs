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
}

/// Result type alias
pub type Result<T> = std::result::Result<T, Error>;
