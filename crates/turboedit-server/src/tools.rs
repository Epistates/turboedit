//! MCP Server wrapper for TurboEdit
//!
//! The actual tool implementations are in turboedit-tools::mcp_tools.
//! This module only handles the MCP protocol wrapping and server lifecycle.

use std::sync::Arc;
use tokio::sync::RwLock;
use turboedit_tools::{
    ExecOptions, FileTools, GitCommitOptions, GitDiffOptions, GitResetOptions, GitStashOptions,
    McpTools, PolicyConfig, ProtocolResult,
};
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
    /// Create new server with specified working directory and default policy.
    pub fn new(working_dir: impl AsRef<std::path::Path>) -> Self {
        Self::with_policy(working_dir, PolicyConfig::default())
    }

    /// Create new server with a specific policy configuration.
    pub fn with_policy(
        working_dir: impl AsRef<std::path::Path>,
        policy: PolicyConfig,
    ) -> Self {
        let file_tools = FileTools::new(working_dir);
        let mcp_tools = McpTools::with_policy(file_tools, policy);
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
    version = "0.3.0"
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

    // ==================== COMMAND EXECUTION ====================

    /// Run an arbitrary command. Routes through the permission policy: common
    /// dev binaries (cargo, pnpm, python, go, git, …) auto-allow, denylisted
    /// commands fail closed, everything else asks the user via MCP elicitation.
    #[tool(
        description = "Execute a process and capture stdout/stderr. Routes through the permission policy — risky commands prompt the user via MCP elicitation. Use for running tests, builds, linters, scripts. Args: command (binary), argv (positional args, e.g. [\"build\", \"--release\"]), options (cwd/env/stdin/timeout_secs/output_cap_bytes)"
    )]
    async fn turboedit__exec(
        &self,
        ctx: &RequestContext,
        command: String,
        argv: Vec<String>,
        options: Option<serde_json::Value>,
    ) -> McpResult<serde_json::Value> {
        let opts: ExecOptions = options
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| McpError::invalid_params(format!("invalid options: {}", e)))?
            .unwrap_or_default();
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.exec(Some(ctx), command, argv, opts).await)
    }

    /// Locate a binary on PATH. Read-only — never prompts.
    #[tool(
        description = "Locate a binary on PATH. Returns its absolute path or `found: false`. Read-only, no permission prompt."
    )]
    async fn turboedit__which(&self, command: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.which(command).await)
    }

    /// Snapshot of host OS, shell, PATH, and detected toolchain versions.
    #[tool(
        description = "Report OS, architecture, shell, PATH entries, and detected toolchain versions (rustc/cargo/node/python/go/git/docker). Read-only, no permission prompt. Useful at session start to know what's available."
    )]
    async fn turboedit__env_info(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.env_info().await)
    }

    // ==================== PARTIAL READS (large files) ====================

    /// Read a 1-indexed inclusive line range. Memory-efficient.
    #[tool(
        description = "Read lines [start_line, end_line] (1-indexed, inclusive) from a file without loading the rest. Use for files too large to read whole."
    )]
    async fn turboedit__read_lines(
        &self,
        path: String,
        start_line: usize,
        end_line: Option<usize>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.read_lines(path, start_line, end_line).await)
    }

    /// First N lines of a file.
    #[tool(
        description = "Read the first N lines of a file. Memory-efficient — streams from start."
    )]
    async fn turboedit__head(&self, path: String, lines: usize) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.head(path, lines).await)
    }

    /// Last N lines of a file (efficient — seeks from end).
    #[tool(
        description = "Read the last N lines of a file. Memory-efficient — seeks from end. Use for log tails."
    )]
    async fn turboedit__tail(&self, path: String, lines: usize) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.tail(path, lines).await)
    }

    /// Read a byte range from a file.
    #[tool(
        description = "Read a byte range [start, end) from a file. `end` defaults to file size. Returns the slice as UTF-8 (lossy at boundaries)."
    )]
    async fn turboedit__read_range(
        &self,
        path: String,
        start: u64,
        end: Option<u64>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.read_range(path, start, end).await)
    }

    // ==================== GIT READ TOOLS (no permission) ====================

    /// Generate a unified diff. Read-only.
    #[tool(
        description = "Generate `git diff`. Options: paths (limit to specific files), staged (true for `--staged`), base (compare against ref), context (lines of context). Read-only — no permission prompt."
    )]
    async fn turboedit__git_diff(
        &self,
        options: Option<serde_json::Value>,
    ) -> McpResult<serde_json::Value> {
        let opts: GitDiffOptions = options
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| McpError::invalid_params(format!("invalid options: {}", e)))?
            .unwrap_or_default();
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_diff(opts).await)
    }

    /// `git log` — recent commits.
    #[tool(
        description = "Recent commits via `git log`. Returns hash, short_hash, author, ISO date, subject. Read-only."
    )]
    async fn turboedit__git_log(
        &self,
        limit: Option<usize>,
        path: Option<String>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_log(limit, path).await)
    }

    /// `git show REF` — show a specific commit / object.
    #[tool(
        description = "`git show REF` — full commit message + diff for a single revision. Read-only."
    )]
    async fn turboedit__git_show(&self, reference: String) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_show(reference).await)
    }

    /// List local & remote branches.
    #[tool(description = "List all local & remote branches with current-marker. Read-only.")]
    async fn turboedit__git_branch_list(&self) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_branch_list().await)
    }

    /// `git blame` — line attribution for a file.
    #[tool(
        description = "`git blame` for a path. Optional `line` restricts output to a single line. Read-only."
    )]
    async fn turboedit__git_blame(
        &self,
        path: String,
        line: Option<u32>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_blame(path, line).await)
    }

    // ==================== GIT WRITE TOOLS (policy-gated) ====================

    /// `git add` — stage paths.
    #[tool(
        description = "`git add PATHS` — stage files. Routes through the permission policy as a GitWrite action."
    )]
    async fn turboedit__git_add(
        &self,
        ctx: &RequestContext,
        paths: Vec<String>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_add(Some(ctx), paths).await)
    }

    /// `git commit -m MESSAGE`. Honors hooks unless options.no_verify=true.
    #[tool(
        description = "`git commit` with message. Options: message (required), all (commit -a), amend, no_verify. Policy-gated. NEVER pass no_verify=true unless the operator explicitly asked."
    )]
    async fn turboedit__git_commit(
        &self,
        ctx: &RequestContext,
        options: serde_json::Value,
    ) -> McpResult<serde_json::Value> {
        let opts: GitCommitOptions = serde_json::from_value(options)
            .map_err(|e| McpError::invalid_params(format!("invalid options: {}", e)))?;
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_commit(Some(ctx), opts).await)
    }

    /// `git checkout TARGET` (with optional `-b` create).
    #[tool(
        description = "Switch branches / files. With create=true, creates a new branch (`git checkout -b TARGET`). Policy-gated."
    )]
    async fn turboedit__git_checkout(
        &self,
        ctx: &RequestContext,
        target: String,
        create: Option<bool>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(
            tools
                .git_checkout(Some(ctx), target, create.unwrap_or(false))
                .await,
        )
    }

    /// `git reset` — soft / mixed / hard, optionally path-scoped.
    #[tool(
        description = "`git reset`. Options: target (default HEAD), mode (soft|mixed|hard), paths (path-scoped reset). Hard resets DESTROY working-tree changes — always policy-gated."
    )]
    async fn turboedit__git_reset(
        &self,
        ctx: &RequestContext,
        options: Option<serde_json::Value>,
    ) -> McpResult<serde_json::Value> {
        let opts: GitResetOptions = options
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| McpError::invalid_params(format!("invalid options: {}", e)))?
            .unwrap_or(GitResetOptions {
                target: None,
                mode: turboedit_tools::GitResetMode::Mixed,
                paths: vec![],
            });
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_reset(Some(ctx), opts).await)
    }

    /// Create a branch.
    #[tool(
        description = "Create a branch (`git branch NAME [START_POINT]`). Policy-gated. Does NOT switch — pair with git_checkout if you want that."
    )]
    async fn turboedit__git_branch_create(
        &self,
        ctx: &RequestContext,
        name: String,
        start_point: Option<String>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_branch_create(Some(ctx), name, start_point).await)
    }

    /// Delete a branch.
    #[tool(
        description = "Delete a branch. With force=true uses `-D` (force delete unmerged). Policy-gated."
    )]
    async fn turboedit__git_branch_delete(
        &self,
        ctx: &RequestContext,
        name: String,
        force: Option<bool>,
    ) -> McpResult<serde_json::Value> {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(
            tools
                .git_branch_delete(Some(ctx), name, force.unwrap_or(false))
                .await,
        )
    }

    /// `git stash` — push/pop/apply/drop/list.
    #[tool(
        description = "`git stash` operations. Options: action (push|pop|apply|drop|list), message (push only), include_untracked (push only). All except list are policy-gated."
    )]
    async fn turboedit__git_stash(
        &self,
        ctx: &RequestContext,
        options: serde_json::Value,
    ) -> McpResult<serde_json::Value> {
        let opts: GitStashOptions = serde_json::from_value(options)
            .map_err(|e| McpError::invalid_params(format!("invalid options: {}", e)))?;
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_stash(Some(ctx), opts).await)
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
