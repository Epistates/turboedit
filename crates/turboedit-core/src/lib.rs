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
//!
//! ## Example
//! ```
//! use turboedit_core::prelude::*;
//!
//! let engine = EditEngine::new();
//! let input = "<<<<<<< SEARCH\nlet x = 1;\n=======\nlet x = 2;\n>>>>>>> REPLACE";
//! let blocks = engine.parse_blocks(input)?;
//! let (result, updated) = engine.apply_edits_with_content("fn f() {\n    let x = 1;\n}\n", &blocks, true)?;
//! assert!(result.success);
//! assert!(result.match_strategies[0].is_exact());
//! assert_eq!(updated, "fn f() {\n    let x = 2;\n}\n");
//! let stats = diff_stats("fn f() {\n    let x = 1;\n}\n", &updated);
//! assert_eq!(stats, DiffStats { lines_added: 1, lines_removed: 1, hunks: 1 });
//! # Ok::<(), turboedit_core::Error>(())
//! ```
//!
//! Strict exact-only matching disables indentation, whitespace, and fuzzy fallbacks:
//! ```
//! use turboedit_core::{EditConfig, EditEngine, SearchReplaceBlock};
//!
//! let strict = EditEngine::with_config(EditConfig::exact_only());
//! let block = SearchReplaceBlock {
//!     search: "return 42;".into(),
//!     replace: "return 99;".into(),
//! };
//! assert!(strict.apply_blocks("    return 42;\n", &[block.clone()]).is_ok());
//! assert!(strict.apply_blocks("    return 43;\n", &[block]).is_err());
//! ```

pub mod edit;
pub mod error;

pub use edit::{
    ConflictRegion, DiffStats, EditConfig, EditEngine, EditResult, HistoryManager, MatchStrategy,
    MergeResult, SEARCH_REPLACE_FORMAT_EXAMPLE, SearchReplaceBlock, SearchResult, Snapshot,
    SnapshotInfo, compute_hash, diff_stats,
};
pub use error::{Error, Result};

/// Re-export commonly used types
pub mod prelude {
    pub use crate::edit::{
        ConflictRegion, DiffStats, EditConfig, EditEngine, EditResult, HistoryManager,
        MatchStrategy, MergeResult, SEARCH_REPLACE_FORMAT_EXAMPLE, SearchReplaceBlock,
        SearchResult, SnapshotInfo, compute_hash, diff_stats,
    };
    pub use crate::error::{Error, Result};
}
