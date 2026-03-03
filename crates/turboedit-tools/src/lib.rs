//! Tools for file operations with persistent snapshot storage
//!
//! This module provides:
//! - File operations with SIMD-accelerated search
//! - Persistent snapshot storage via SQLite with WAL mode
//! - 3-way merge using reconcile-text
//! - Unified diff parsing via diffy
//! - Git integration via gix
//! - Rate limiting and idempotency support
//! - OpenTelemetry metrics and tracing

pub mod file_tools;
pub mod mcp_tools;
pub mod metrics;
pub mod response;
pub mod semantic;

pub use file_tools::{
    // Core file tools
    FileTools,
    FileToolsConfig,
    SnapshotStore,
    SnapshotStoreStatus,
    SnapshotStats,
    WorkspaceSnapshotMeta,
    // Result types
    ApplyPatchResult,
    BatchEditOp,
    BatchEditResponse,
    BatchEditResult,
    BatchReadResponse,
    BatchReadResult,
    BatchSummary,
    BulkOpDetails,
    BulkOperationOptions,
    BulkOperationResult,
    CreateDirResult,
    DeleteResult,
    DuplicateFilesResult,
    DuplicateGroup,
    FilePreview,
    FileReplaceChange,
    FileSearchResult,
    FileStats,
    FindAndReplaceOptions,
    FindAndReplaceResult,
    GitStatusInfo,
    JsonGetResult,
    JsonSetResult,
    LargeFileInfo,
    ListFilesOptions,
    MergeResult,
    PartialReadResult,
    SearchMatch,
    TreeNode,
    WorkingDirInfo,
    WorkspaceSnapshot,
};
pub use mcp_tools::{McpTools, ProtocolResult};
pub use metrics::{get_metrics, init_metrics, MetricsSummary, OperationGuard, TurboEditMetrics};
pub use response::StandardResponse;
pub use semantic::{Language, SemanticEngine, SemanticItem};
pub use turboedit_core::{
    ConflictRegion, EditConfig, EditEngine, EditResult, MatchStrategy,
    MergeResult as CoreMergeResult, SearchReplaceBlock, SearchResult, SnapshotInfo,
};
