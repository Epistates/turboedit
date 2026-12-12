//! LLM-optimized file editing with SEARCH/REPLACE blocks
//!
//! Inspired by aider's proven approach that reduced GPT-4 laziness by 3X.
//! Uses git merge conflict syntax which LLMs know intimately from training data.
//!
//! ## Implementation
//! Uses best-in-class Rust libraries:
//! - `ropey` for efficient text representation
//! - `stringzilla` for SIMD-accelerated search
//! - `diffy` for unified diff generation and patch application
//! - `reconcile-text` for conflict-free text reconciliation
//! - `imbl` for efficient snapshots and rollback

pub mod edit;
pub mod error;

pub use edit::{
    ConflictRegion, EditConfig, EditEngine, EditResult, HistoryManager, MatchStrategy, MergeResult,
    SEARCH_REPLACE_FORMAT_EXAMPLE, SearchReplaceBlock, SearchResult, Snapshot, SnapshotInfo,
    compute_hash,
};
pub use error::{Error, Result};

/// Re-export commonly used types
pub mod prelude {
    pub use crate::edit::{
        ConflictRegion, EditConfig, EditEngine, EditResult, HistoryManager, MatchStrategy,
        MergeResult, SEARCH_REPLACE_FORMAT_EXAMPLE, SearchReplaceBlock, SearchResult, SnapshotInfo,
        compute_hash,
    };
    pub use crate::error::{Error, Result};
}
