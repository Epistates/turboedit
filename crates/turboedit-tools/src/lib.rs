//! Tools for file operations with persistent snapshot storage
//!
//! This module provides:
//! - File operations with SIMD-accelerated search
//! - Persistent snapshot storage via SQLite with WAL mode
//! - Conflict-free 3-way text reconciliation using reconcile-text
//! - Unified diff parsing via diffy
//! - Git integration via gix
//! - Rate limiting and request IDs
//! - OpenTelemetry metrics and tracing

pub mod command_tools;
pub mod file_tools;
pub mod git_tools;
pub mod mcp_tools;
pub mod metrics;
pub mod policy;
pub mod response;
pub mod roots;
pub mod semantic;
pub mod snapshot_store;
pub mod storage;

pub use command_tools::{
    CommandTools, DEFAULT_EXEC_TIMEOUT_SECS, DEFAULT_OUTPUT_CAP_BYTES, EnvInfo, ExecOptions,
    ExecOptionsArg, ExecResult, MAX_EXEC_TIMEOUT_SECS, MAX_OUTPUT_CAP_BYTES, WhichResult,
};
pub use file_tools::{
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
    // Core file tools
    FileTools,
    FileToolsConfig,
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
    SnapshotStats,
    SnapshotStore,
    SnapshotStoreStatus,
    TreeNode,
    WorkingDirInfo,
    WorkspaceSnapshot,
    WorkspaceSnapshotMeta,
};
pub use git_tools::{
    GitBranchInfo, GitCommitOptions, GitDiffOptions, GitLogEntry, GitOutput, GitResetMode,
    GitResetOptions, GitStashAction, GitStashOptions, GitTools,
};
pub use mcp_tools::{McpTools, ProtocolResult};
pub use metrics::{MetricsSummary, OperationGuard, TurboEditMetrics, get_metrics, init_metrics};
pub use policy::{
    Action as PolicyAction, DefaultPolicy, McpProtocolError, PermissionDecision, PolicyConfig,
    PolicyEngine,
};
pub use response::StandardResponse;
pub use roots::{AccessMode, NamedRoot, ResolvedRootPath, RootInfo, RootResolver};
pub use semantic::{Language, SemanticEngine, SemanticItem};
pub use turboedit_core::{
    ConflictRegion, DiffStats, EditConfig, EditEngine, EditResult, MatchStrategy,
    MergeResult as CoreMergeResult, SearchReplaceBlock, SearchResult, SnapshotInfo, diff_stats,
};
