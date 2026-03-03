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
impl TurboEditServer {
    /// Read file contents
    #[tool(
        description = "Read complete contents of a file",
        usage = "Use before editing or analyzing files. Returns content and hash for conflict detection",
        performance = "Fast (<10ms typical)",
        related = ["write_file", "edit_file"],
        examples = ["README.md", "src/main.rs", "config.json"]
    )]
    async fn read_file(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.read_file(path).await)
    }

    /// Write file contents
    #[tool(
        description = "Write or overwrite file contents (creates parent directories as needed)",
        usage = "Use for creating new files or completely replacing existing ones. For targeted edits, use edit_file instead",
        performance = "Moderate (<50ms typical)",
        related = ["read_file", "edit_file"],
        examples = []
    )]
    async fn write_file(&self, path: String, content: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.write_file(path, content).await)
    }

    /// Edit file using SEARCH/REPLACE blocks
    #[tool(
        description = "Apply targeted edits using SEARCH/REPLACE blocks (safer than full overwrite, uses aider-inspired git merge conflict syntax)",
        usage = "Use for precise modifications without reading/writing entire file. Requires exact match of search text. Supports optional content hash for conflict detection and dry_run mode for preview. Returns applied changes, rejected changes, and new hash. LLM-optimized with fuzzy matching (indentation-preserving, whitespace-insensitive, Levenshtein distance). Reduces GPT-4 laziness by 3X.",
        performance = "Fast (<30ms typical). More efficient than read+write cycle for small edits",
        related = ["read_file", "write_file"],
        examples = []
    )]
    async fn edit_file(
        &self,
        path: String,
        edits: String,
        expected_hash: Option<String>,
        dry_run: Option<bool>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.edit_file(path, edits, expected_hash, dry_run.unwrap_or(false)).await)
    }

    /// Delete file
    #[tool(
        description = "Permanently delete a file (idempotent - succeeds if file doesn't exist)",
        usage = "Use to remove unwanted files. Idempotent - safe to call multiple times. Returns deleted=true if file was removed, already_deleted=true if file didn't exist",
        performance = "Fast (<20ms typical)",
        related = ["read_file", "move_file"],
        examples = []
    )]
    async fn delete_file(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.delete_file(path).await)
    }

    /// Move or rename file
    #[tool(
        description = "Move or rename a file (creates parent directories as needed)",
        usage = "Use to reorganize files or rename. Not idempotent",
        performance = "Fast (<50ms typical)",
        related = ["copy_file", "delete_file"],
        examples = []
    )]
    async fn move_file(&self, from: String, to: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.move_file(from, to).await)
    }

    /// Copy file
    #[tool(
        description = "Copy a file to a new location (creates parent directories as needed)",
        usage = "Use to duplicate files. Creates new file, original remains unchanged",
        performance = "Moderate (depends on file size)",
        related = ["move_file", "write_file"],
        examples = []
    )]
    async fn copy_file(&self, from: String, to: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.copy_file(from, to).await)
    }

    /// List directory contents
    #[tool(
        description = "List all files and directories in a directory",
        usage = "Use to explore directory structure",
        performance = "Fast (<50ms typical)",
        related = ["create_directory"],
        examples = []
    )]
    async fn list_directory(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.list_directory(path).await)
    }

    /// Create directory
    #[tool(
        description = "Create a directory (creates parent directories as needed)",
        usage = "Use to set up directory structure. Idempotent (succeeds if already exists)",
        performance = "Fast (<20ms typical)",
        related = ["list_directory"],
        examples = []
    )]
    async fn create_directory(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.create_directory(path).await)
    }

    /// Check if path exists
    #[tool(
        description = "Check if a file or directory exists",
        usage = "Use to verify paths before operations",
        performance = "Instant (<1ms)",
        related = ["is_file", "is_directory"],
        examples = []
    )]
    async fn exists(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.exists(path).await)
    }

    /// Check if path is a file
    #[tool(
        description = "Check if a path is a file (not a directory)",
        usage = "Use to verify file type before operations",
        performance = "Instant (<1ms)",
        related = ["exists", "is_directory"],
        examples = []
    )]
    async fn is_file(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.is_file(path).await)
    }

    /// Check if path is a directory
    #[tool(
        description = "Check if a path is a directory (not a file)",
        usage = "Use to verify directory type before operations",
        performance = "Instant (<1ms)",
        related = ["exists", "is_file"],
        examples = []
    )]
    async fn is_directory(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.is_directory(path).await)
    }

    // ==================== History Management Tools ====================

    /// Create a snapshot of file for rollback
    #[tool(
        description = "Create a snapshot of current file state for rollback capability",
        usage = "Use before making risky changes to enable rollback",
        performance = "Fast (<20ms typical)",
        related = ["rollback", "list_snapshots"],
        examples = []
    )]
    async fn snapshot(
        &self,
        path: String,
        message: Option<String>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.snapshot(path, message).await)
    }

    /// Rollback file to a previous snapshot
    #[tool(
        description = "Restore file to a previous snapshot state",
        usage = "Use to undo changes by restoring from snapshot hash",
        performance = "Fast (<30ms typical)",
        related = ["snapshot", "list_snapshots"],
        examples = []
    )]
    async fn rollback(&self, path: String, hash: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.rollback(path, hash).await)
    }

    /// List all snapshots for a file
    #[tool(
        description = "List all available snapshots for a file",
        usage = "Use to see snapshot history before rollback",
        performance = "Fast (<10ms typical)",
        related = ["snapshot", "rollback"],
        examples = []
    )]
    async fn list_snapshots(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.list_snapshots(path).await)
    }

    /// Clear history for a file
    #[tool(
        description = "Clear all snapshot history for a file",
        usage = "Use to free up memory by removing old snapshots",
        performance = "Instant (<1ms)",
        related = ["snapshot", "list_snapshots"],
        examples = []
    )]
    async fn clear_history(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.clear_history(path).await)
    }

    // ==================== Phase 1: Search, Diff, Stats Tools ====================

    /// Search for pattern in file using SIMD-accelerated stringzilla
    #[tool(
        description = "Search for a pattern in a file with SIMD acceleration. Returns all matches with line numbers and context",
        usage = "Use to find occurrences before editing. Returns line, column, and context for each match",
        performance = "Very fast (<20ms typical, SIMD-accelerated)",
        related = ["edit_file", "read_file"],
        examples = []
    )]
    async fn find_in_file(&self, path: String, pattern: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.find_in_file(path, pattern).await)
    }

    /// Generate unified diff between two files
    #[tool(
        description = "Generate a unified diff showing differences between two files",
        usage = "Use to compare files before merging or to understand changes",
        performance = "Moderate (depends on file sizes)",
        related = ["diff_versions"],
        examples = []
    )]
    async fn diff_files(&self, path1: String, path2: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.diff_files(path1, path2).await)
    }

    /// Generate diff between two snapshot versions
    #[tool(
        description = "Generate a unified diff between two snapshot versions of a file",
        usage = "Use to review changes between snapshots",
        performance = "Fast (<30ms typical)",
        related = ["diff_files", "list_snapshots"],
        examples = []
    )]
    async fn diff_versions(
        &self,
        path: String,
        hash1: String,
        hash2: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.diff_versions(path, hash1, hash2).await)
    }

    /// Get file statistics and metadata
    #[tool(
        description = "Get file statistics including size, timestamps, and permissions",
        usage = "Use to check file metadata before operations",
        performance = "Instant (<1ms)",
        related = ["exists", "is_file"],
        examples = []
    )]
    async fn file_stats(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.file_stats(path).await)
    }

    /// Get directory tree structure
    #[tool(
        description = "Generate a tree view of directory structure up to specified depth",
        usage = "Use to understand project structure. Default depth is 3 levels",
        performance = "Moderate (depends on directory size)",
        related = ["list_directory"],
        examples = []
    )]
    async fn tree(&self, path: String, max_depth: Option<usize>) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.tree(path, max_depth).await)
    }

    // ==================== Phase 2: Batch and Patch Tools ====================

    /// Batch read multiple files at once
    #[tool(
        description = "Read multiple files in a single operation. Returns results for all files with success/failure status",
        usage = "Use to read multiple files efficiently. Failed reads don't stop the batch",
        performance = "Fast (parallel reads)",
        related = ["read_file", "batch_edit"],
        examples = []
    )]
    async fn batch_read(&self, paths: Vec<String>) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.batch_read(paths).await)
    }

    /// Batch edit/write/delete operations
    #[tool(
        description = "Perform multiple edit/write/delete operations in a single batch. Supports atomic multi-file refactors",
        usage = "Use for large refactors across multiple files. Each operation can be edit, write, or delete type",
        performance = "Fast (sequential execution with good error handling)",
        related = ["edit_file", "write_file", "delete_file"],
        examples = []
    )]
    async fn batch_edit(&self, operations: Vec<serde_json::Value>) -> McpResult<serde_json::Value> {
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
        description = "Create a unified diff patch comparing current file with new content using dissimilar",
        usage = "Use to generate patches for review or later application. More efficient than full content for large files",
        performance = "Fast (<30ms typical)",
        related = ["apply_patch"],
        examples = []
    )]
    async fn create_patch(
        &self,
        path: String,
        new_content: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.create_patch(path, new_content).await)
    }

    /// Apply a patch to a file
    #[tool(
        description = "Apply a unified diff patch to a file",
        usage = "Use to apply previously generated patches. Supports standard unified diff format",
        performance = "Fast (<30ms typical)",
        related = ["create_patch"],
        examples = []
    )]
    async fn apply_patch(&self, path: String, patch: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.apply_patch(path, patch).await)
    }

    // ==================== Phase 3: Merge and Multi-File Search Tools ====================

    /// 3-way merge for concurrent edits
    #[tool(
        description = "Perform 3-way merge using reconcile-text to handle concurrent edits. Merges changes from base version to current with their changes",
        usage = "Use when LLM and user both edited file. Requires base snapshot hash. Automatically resolves conflicts when possible",
        performance = "Fast (<50ms typical)",
        related = ["snapshot", "rollback"],
        examples = []
    )]
    async fn merge_file(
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
        description = "Search for pattern across multiple files with SIMD acceleration. Supports glob patterns and depth limits",
        usage = "Use to find occurrences across project. Returns all matches with file paths, line numbers, and context",
        performance = "Moderate (depends on directory size and depth)",
        related = ["find_in_file", "edit_file"],
        examples = []
    )]
    async fn find_in_files(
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
        description = "Get information about the current working directory including path, permissions, and accessibility",
        usage = "Use at the start of a session to understand where you're working. Returns path, read/write permissions, and canonical path",
        performance = "Instant (<1ms)",
        related = ["list_files_recursive", "list_directory"],
        examples = []
    )]
    async fn get_working_directory(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.get_working_dir().await)
    }

    /// List all files recursively with filtering
    #[tool(
        description = "Recursively list all files in the working directory with optional filtering by pattern, file type, and depth. Respects .gitignore by default",
        usage = "Use to discover files in the project. Supports glob patterns (e.g., '**/*.rs'), file type filtering, max depth, and .gitignore respect. Much more efficient than manual traversal",
        performance = "Fast (<100ms for typical projects)",
        related = ["list_directory", "find_in_files", "tree"],
        examples = []
    )]
    async fn list_files_recursive(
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
        description = "Search and replace text across multiple files with support for regex, case-sensitivity, whole-word matching, and dry-run preview. Integrated workflow for refactoring",
        usage = "Use for project-wide refactoring. Supports dry_run mode to preview changes before applying. Returns detailed results including files modified, replacement counts, and errors. Much safer and faster than manual find-replace",
        performance = "Fast (depends on file count and size)",
        related = ["find_in_files", "batch_edit"],
        examples = []
    )]
    async fn find_and_replace(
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
        description = "Create a snapshot of all files in the workspace (or filtered subset). Useful for creating save points before major refactoring",
        usage = "Use before risky operations to create a restore point. Can filter by glob patterns. Each file is individually snapshotted with the same message",
        performance = "Moderate (depends on file count)",
        related = ["snapshot", "restore_workspace_snapshot", "list_workspace_snapshots"],
        examples = []
    )]
    async fn create_workspace_snapshot(
        &self,
        message: String,
        filters: Option<Vec<String>>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.create_workspace_snapshot(message, filters).await)
    }

    /// Restore a workspace snapshot
    #[tool(
        description = "Restore all files from a workspace snapshot (currently simplified - use individual file rollback)",
        usage = "Use to restore a previous workspace state. Note: This is a simplified implementation",
        performance = "Moderate",
        related = ["create_workspace_snapshot", "rollback"],
        examples = []
    )]
    async fn restore_workspace_snapshot(
        &self,
        workspace_hash: String,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.restore_workspace_snapshot(workspace_hash).await)
    }

    /// List all workspace snapshots
    #[tool(
        description = "List all workspace snapshots with metadata",
        usage = "Use to see available workspace restore points",
        performance = "Fast",
        related = ["create_workspace_snapshot", "list_snapshots"],
        examples = []
    )]
    async fn list_workspace_snapshots(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.list_workspace_snapshots().await)
    }

    /// Get a value from a JSON file using JSONPath
    #[tool(
        description = "Query a JSON file using JSONPath syntax (e.g., '$.package.version'). Returns the matching value(s)",
        usage = "Use to read specific values from JSON config files without parsing the entire file. Supports complex JSONPath queries",
        performance = "Fast (<20ms typical)",
        related = ["json_set", "read_file"],
        examples = []
    )]
    async fn json_get(&self, path: String, json_path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.json_get(path, json_path).await)
    }

    /// Set a value in a JSON file using JSONPath
    #[tool(
        description = "Update a specific value in a JSON file using JSONPath syntax. Creates intermediate objects as needed. Preserves formatting",
        usage = "Use to update config files programmatically. Safer than manual editing. Returns old and new hashes for verification",
        performance = "Fast (<30ms typical)",
        related = ["json_get", "edit_file"],
        examples = []
    )]
    async fn json_set(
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
        description = "Move multiple files matching a glob pattern to a destination directory. Supports dry-run preview and automatic snapshots",
        usage = "Use for reorganizing multiple files at once. Much faster and safer than individual moves. Supports dry_run to preview, automatic snapshots for rollback, and max_files safety limit",
        performance = "Fast (parallel pattern matching, sequential moves)",
        related = ["move_file", "list_files_recursive", "bulk_delete"],
        examples = []
    )]
    async fn bulk_move(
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
        description = "Delete multiple files matching a glob pattern. ALWAYS use dry_run first! Supports automatic snapshots for safety",
        usage = "Use for cleanup operations. CRITICAL: Always run with dry_run:true first to preview. Creates snapshots before deletion for rollback. Safety limit: max 100 files by default",
        performance = "Fast (parallel pattern matching, sequential deletes)",
        related = ["delete_file", "list_files_recursive", "bulk_move"],
        examples = []
    )]
    async fn bulk_delete(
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
        description = "Find all files larger than a specified size threshold. Returns files sorted by size (largest first) with human-readable formatting",
        usage = "Use for project health monitoring and storage optimization. Threshold in bytes (e.g., 1048576 for 1MB, 10485760 for 10MB)",
        performance = "Moderate (scans all files)",
        related = ["file_stats", "find_duplicates", "list_files_recursive"],
        examples = []
    )]
    async fn find_large_files(&self, size_threshold_bytes: u64) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.find_large_files(size_threshold_bytes).await)
    }

    /// Find duplicate files based on content hash
    #[tool(
        description = "Find all duplicate files in the workspace using BLAKE3 content hashing. Returns groups of duplicates sorted by wasted space",
        usage = "Use for storage optimization and identifying redundant files. Shows total wasted space and groups files by identical content. Fast BLAKE3 hashing",
        performance = "Moderate to slow (hashes all file contents)",
        related = ["find_large_files", "bulk_delete"],
        examples = []
    )]
    async fn find_duplicates(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.find_duplicates().await)
    }

    /// Semantic search in code using tree-sitter
    #[tool(
        description = "Analyze code file to identify semantic blocks like functions, classes, and structs using tree-sitter. Supports Rust, Python, JS/TS, Go, C#, C++, and Java",
        usage = "Use to understand code structure and navigate large files. Returns a list of symbols with their kind and line ranges. Much more accurate than regex search for finding definitions",
        performance = "Fast (<20ms typical, incremental parsing)",
        related = ["read_file", "find_in_file"],
        examples = ["src/main.rs", "app.py"]
    )]
    async fn semantic_search(&self, path: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.semantic_search(path).await)
    }

    /// Merge JSON objects or arrays
    #[tool(
        description = "Merge JSON updates into a file. For objects: merges keys. For arrays: appends elements. Type-safe with validation",
        usage = "Use to add/update multiple fields at once. More efficient than multiple json_set calls. Preserves pretty formatting. Only works for matching types (object+object or array+array)",
        performance = "Fast (<30ms typical)",
        related = ["json_get", "json_set"],
        examples = []
    )]
    async fn json_merge(
        &self,
        path: String,
        updates: serde_json::Value,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.json_merge(path, updates).await)
    }

    /// Get git status for the working directory
    #[tool(
        description = "Get git repository status including current branch and file changes. Returns gracefully if not a git repository",
        usage = "Use to check VCS state before/after operations. Provides context for file editing decisions. Shows branch, modified, added, deleted, and untracked files",
        performance = "Fast (<50ms typical)",
        related = ["diff_files", "diff_versions"],
        examples = []
    )]
    async fn git_status(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_status().await)
    }

    // ==================== SERVER HEALTH ====================

    /// Health check endpoint
    #[tool(
        description = "Get server health status, configuration, and capabilities. Use for monitoring and diagnostics",
        usage = "Use to verify server is running and check current configuration. Returns status, version, working directory, snapshot store info, config limits, and available capabilities",
        performance = "Instant (<1ms)",
        related = ["get_working_directory"],
        examples = []
    )]
    async fn health_check(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.health_check().await)
    }
}
