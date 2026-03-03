//! MCP Server wrapper for TurboEdit
//!
//! The actual tool implementations are in turboedit-tools::mcp_tools.
//! This module only handles the MCP protocol wrapping and server lifecycle.

use std::sync::Arc;
use tokio::sync::RwLock;
use turboedit_tools::{FileTools, McpTools, ProtocolResult};
use turbomcp::prelude::*;

/// Convert ProtocolResult<Value> to McpResult<Value>
fn protocol_to_mcp(result: ProtocolResult<serde_json::Value>) -> McpResult<serde_json::Value> {
    result.map_err(|e| McpError::internal(e.to_string()))
}

/// TurboEdit MCP Server - General-purpose file editing
#[derive(Clone)]
pub struct TurboEditServer {
    mcp_tools: Arc<RwLock<McpTools>>,
}

impl TurboEditServer {
    /// Create new server with specified working directory
    pub fn new(working_dir: impl AsRef<std::path::Path>) -> Self {
        let file_tools = FileTools::new(working_dir);
        let mcp_tools = McpTools::new(file_tools);
        Self {
            mcp_tools: Arc::new(RwLock::new(mcp_tools)),
        }
    }

    /// Create server with current working directory
    pub fn with_cwd() -> McpResult<Self> {
        let file_tools = FileTools::with_cwd()
            .map_err(|e| McpError::internal(format!("Failed to get CWD: {}", e)))?;
        let mcp_tools = McpTools::new(file_tools);
        Ok(Self {
            mcp_tools: Arc::new(RwLock::new(mcp_tools)),
        })
    }
}

impl Default for TurboEditServer {
    fn default() -> Self {
        Self::with_cwd().expect("Failed to create default TurboEditServer")
    }
}

#[turbomcp::server(
    name = "turboedit",
    version = "0.2.0"
)]
#[allow(non_snake_case)]
impl TurboEditServer {
    /// Read file contents
    #[tool(description = "Read complete contents of a file")]
    async fn turboedit__read_file(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.read_file(path).await)
    }

    /// Write file contents
    #[tool(description = "Write or overwrite file contents (creates parent directories as needed)")]
    async fn turboedit__write_file(
        &self,
        path: String,
        content: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.write_file(path, content).await)
    }

    /// Edit file using SEARCH/REPLACE blocks
    #[tool(
        description = "Apply targeted edits using SEARCH/REPLACE blocks (safer than full overwrite, uses aider-inspired git merge conflict syntax)"
    )]
    async fn turboedit__edit_file(
        &self,
        path: String,
        edits: String,
        expected_hash: Option<String>,
        dry_run: Option<bool>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(
            tools
                .edit_file(path, edits, expected_hash, dry_run.unwrap_or(false))
                .await,
        )
    }

    /// Delete file
    #[tool(description = "Permanently delete a file (idempotent - succeeds if file doesn't exist)")]
    async fn turboedit__delete_file(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.delete_file(path).await)
    }

    /// Move or rename file
    #[tool(description = "Move or rename a file (creates parent directories as needed)")]
    async fn turboedit__move_file(&self, from: String, to: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.move_file(from, to).await)
    }

    /// Copy file
    #[tool(description = "Copy a file to a new location (creates parent directories as needed)")]
    async fn turboedit__copy_file(&self, from: String, to: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.copy_file(from, to).await)
    }

    /// List directory contents
    #[tool(description = "List all files and directories in a directory")]
    async fn turboedit__list_directory(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.list_directory(path).await)
    }

    /// Create directory
    #[tool(description = "Create a directory (creates parent directories as needed)")]
    async fn turboedit__create_directory(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.create_directory(path).await)
    }

    /// Check if path exists
    #[tool(description = "Check if a file or directory exists")]
    async fn turboedit__exists(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.exists(path).await)
    }

    /// Check if path is a file
    #[tool(description = "Check if a path is a file (not a directory)")]
    async fn turboedit__is_file(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.is_file(path).await)
    }

    /// Check if path is a directory
    #[tool(description = "Check if a path is a directory (not a file)")]
    async fn turboedit__is_directory(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.is_directory(path).await)
    }

    // ==================== History Management Tools ====================

    /// Create a snapshot of file for rollback
    #[tool(description = "Create a snapshot of current file state for rollback capability")]
    async fn turboedit__snapshot(
        &self,
        path: String,
        message: Option<String>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.snapshot(path, message).await)
    }

    /// Rollback file to a previous snapshot
    #[tool(description = "Restore file to a previous snapshot state")]
    async fn turboedit__rollback(
        &self,
        path: String,
        hash: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.rollback(path, hash).await)
    }

    /// List all snapshots for a file
    #[tool(description = "List all available snapshots for a file")]
    async fn turboedit__list_snapshots(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.list_snapshots(path).await)
    }

    /// Clear history for a file
    #[tool(description = "Clear all snapshot history for a file")]
    async fn turboedit__clear_history(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.clear_history(path).await)
    }

    // ==================== Phase 1: Search, Diff, Stats Tools ====================

    /// Search for pattern in file using SIMD-accelerated stringzilla
    #[tool(
        description = "Search for a pattern in a file with SIMD acceleration. Returns all matches with line numbers and context"
    )]
    async fn turboedit__find_in_file(
        &self,
        path: String,
        pattern: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.find_in_file(path, pattern).await)
    }

    /// Generate unified diff between two files
    #[tool(description = "Generate a unified diff showing differences between two files")]
    async fn turboedit__diff_files(
        &self,
        path1: String,
        path2: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.diff_files(path1, path2).await)
    }

    /// Generate diff between two snapshot versions
    #[tool(description = "Generate a unified diff between two snapshot versions of a file")]
    async fn turboedit__diff_versions(
        &self,
        path: String,
        hash1: String,
        hash2: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.diff_versions(path, hash1, hash2).await)
    }

    /// Get file statistics and metadata
    #[tool(description = "Get file statistics including size, timestamps, and permissions")]
    async fn turboedit__file_stats(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.file_stats(path).await)
    }

    /// Get directory tree structure
    #[tool(description = "Generate a tree view of directory structure up to specified depth")]
    async fn turboedit__tree(
        &self,
        path: String,
        max_depth: Option<usize>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.tree(path, max_depth).await)
    }

    // ==================== Phase 2: Batch and Patch Tools ====================

    /// Batch read multiple files at once
    #[tool(
        description = "Read multiple files in a single operation. Returns results for all files with success/failure status"
    )]
    async fn turboedit__batch_read(&self, paths: Vec<String>) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.batch_read(paths).await)
    }

    /// Batch edit/write/delete operations
    #[tool(
        description = "Perform multiple edit/write/delete operations in a single batch. Supports atomic multi-file refactors"
    )]
    async fn turboedit__batch_edit(
        &self,
        operations: Vec<serde_json::Value>,
    ) -> McpResult<serde_json::Value> {
        use turboedit_tools::BatchEditOp;
        let tools = self.mcp_tools.read().await;
        // Convert JSON values to BatchEditOp
        let ops: Vec<BatchEditOp> = operations
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect();
        protocol_to_mcp(tools.batch_edit(ops).await)
    }

    /// Create a patch from new content
    #[tool(
        description = "Create a unified diff patch comparing current file with new content using dissimilar"
    )]
    async fn turboedit__create_patch(
        &self,
        path: String,
        new_content: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.create_patch(path, new_content).await)
    }

    /// Apply a patch to a file
    #[tool(description = "Apply a unified diff patch to a file")]
    async fn turboedit__apply_patch(
        &self,
        path: String,
        patch: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.apply_patch(path, patch).await)
    }

    // ==================== Phase 3: Merge and Multi-File Search Tools ====================

    /// 3-way merge for concurrent edits
    #[tool(
        description = "Perform 3-way merge using reconcile-text to handle concurrent edits. Merges changes from base version to current with their changes"
    )]
    async fn turboedit__merge_file(
        &self,
        path: String,
        base_hash: String,
        their_content: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.merge_file(path, base_hash, their_content).await)
    }

    /// Search across multiple files in a directory
    #[tool(
        description = "Search for pattern across multiple files with SIMD acceleration. Supports glob patterns and depth limits"
    )]
    async fn turboedit__find_in_files(
        &self,
        pattern: String,
        directory: String,
        glob_pattern: Option<String>,
        max_depth: Option<usize>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(
            tools
                .find_in_files(pattern, Some(directory), glob_pattern, max_depth)
                .await,
        )
    }

    // ==================== NEW UX TOOLS ====================

    /// Get information about the working directory
    #[tool(
        description = "Get information about the current working directory including path, permissions, and accessibility"
    )]
    async fn turboedit__get_working_directory(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.get_working_dir().await)
    }

    /// List all files recursively with filtering
    #[tool(
        description = "Recursively list all files in the working directory with optional filtering by pattern, file type, and depth. Respects .gitignore by default"
    )]
    async fn turboedit__list_files_recursive(
        &self,
        pattern: Option<String>,
        options: Option<serde_json::Value>,
    ) -> McpResult<serde_json::Value> {
        use turboedit_tools::ListFilesOptions;
        let tools = self.mcp_tools.read().await;
        // Convert JSON to ListFilesOptions
        let opts = options.and_then(|v| serde_json::from_value::<ListFilesOptions>(v).ok());
        protocol_to_mcp(tools.list_files(pattern, opts).await)
    }

    /// Find and replace text across multiple files
    #[tool(
        description = "Search and replace text across multiple files with support for regex, case-sensitivity, whole-word matching, and dry-run preview. Integrated workflow for refactoring"
    )]
    async fn turboedit__find_and_replace(
        &self,
        pattern: String,
        replacement: String,
        options: Option<serde_json::Value>,
    ) -> McpResult<serde_json::Value> {
        use turboedit_tools::FindAndReplaceOptions;
        let tools = self.mcp_tools.read().await;
        let opts = options.and_then(|v| serde_json::from_value::<FindAndReplaceOptions>(v).ok());
        protocol_to_mcp(tools.find_and_replace(pattern, replacement, opts).await)
    }

    /// Create a workspace-wide snapshot
    #[tool(
        description = "Create a snapshot of all files in the workspace (or filtered subset). Useful for creating save points before major refactoring"
    )]
    async fn turboedit__create_workspace_snapshot(
        &self,
        message: String,
        filters: Option<Vec<String>>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.create_workspace_snapshot(message, filters).await)
    }

    /// Restore a workspace snapshot
    #[tool(
        description = "Restore all files from a workspace snapshot (currently simplified - use individual file rollback)"
    )]
    async fn turboedit__restore_workspace_snapshot(
        &self,
        workspace_hash: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.restore_workspace_snapshot(workspace_hash).await)
    }

    /// List all workspace snapshots
    #[tool(description = "List all workspace snapshots with metadata")]
    async fn turboedit__list_workspace_snapshots(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.list_workspace_snapshots().await)
    }

    /// Get a value from a JSON file using JSONPath
    #[tool(
        description = "Query a JSON file using JSONPath syntax (e.g., '$.package.version'). Returns the matching value(s)"
    )]
    async fn turboedit__json_get(
        &self,
        path: String,
        json_path: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.json_get(path, json_path).await)
    }

    /// Set a value in a JSON file using JSONPath
    #[tool(
        description = "Update a specific value in a JSON file using JSONPath syntax. Creates intermediate objects as needed. Preserves formatting"
    )]
    async fn turboedit__json_set(
        &self,
        path: String,
        json_path: String,
        value: serde_json::Value,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.json_set(path, json_path, value).await)
    }

    // ==================== NICE-TO-HAVE TOOLS ====================

    /// Bulk move files matching a pattern
    #[tool(
        description = "Move multiple files matching a glob pattern to a destination directory. Supports dry-run preview and automatic snapshots"
    )]
    async fn turboedit__bulk_move(
        &self,
        pattern: String,
        destination: String,
        options: Option<serde_json::Value>,
    ) -> McpResult<serde_json::Value> {
        use turboedit_tools::BulkOperationOptions;
        let tools = self.mcp_tools.read().await;
        let opts = options.and_then(|v| serde_json::from_value::<BulkOperationOptions>(v).ok());
        protocol_to_mcp(tools.bulk_move(pattern, destination, opts).await)
    }

    /// Bulk delete files matching a pattern
    #[tool(
        description = "Delete multiple files matching a glob pattern. ALWAYS use dry_run first! Supports automatic snapshots for safety"
    )]
    async fn turboedit__bulk_delete(
        &self,
        pattern: String,
        options: Option<serde_json::Value>,
    ) -> McpResult<serde_json::Value> {
        use turboedit_tools::BulkOperationOptions;
        let tools = self.mcp_tools.read().await;
        let opts = options.and_then(|v| serde_json::from_value::<BulkOperationOptions>(v).ok());
        protocol_to_mcp(tools.bulk_delete(pattern, opts).await)
    }

    /// Find large files over a size threshold
    #[tool(
        description = "Find all files larger than a specified size threshold. Returns files sorted by size (largest first) with human-readable formatting"
    )]
    async fn turboedit__find_large_files(
        &self,
        size_threshold_bytes: u64,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.find_large_files(size_threshold_bytes).await)
    }

    /// Find duplicate files based on content hash
    #[tool(
        description = "Find all duplicate files in the workspace using BLAKE3 content hashing. Returns groups of duplicates sorted by wasted space"
    )]
    async fn turboedit__find_duplicates(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.find_duplicates().await)
    }

    /// Semantic search in code using tree-sitter
    #[tool(
        description = "Analyze code file to identify semantic blocks like functions, classes, and structs using tree-sitter. Supports Rust, Python, JS/TS, Go, C#, C++, and Java"
    )]
    async fn turboedit__semantic_search(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.semantic_search(path).await)
    }

    /// Merge JSON updates into a file
    #[tool(
        description = "Merge JSON updates into a file. For objects: merges keys. For arrays: appends elements. Type-safe with validation"
    )]
    async fn turboedit__json_merge(
        &self,
        path: String,
        updates: serde_json::Value,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.json_merge(path, updates).await)
    }

    /// Get git status for the working directory
    #[tool(
        description = "Get git repository status including current branch and file changes. Returns gracefully if not a git repository"
    )]
    async fn turboedit__git_status(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_status().await)
    }

    // ==================== SERVER HEALTH ====================

    /// Health check endpoint
    #[tool(
        description = "Get server health status, configuration, and capabilities. Use for monitoring and diagnostics"
    )]
    async fn turboedit__health_check(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.health_check().await)
    }
}
