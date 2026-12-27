//! MCP Server wrapper for TurboEdit
//!
//! The actual tool implementations are in turboedit-tools::mcp_tools.
//! This module only handles the MCP protocol wrapping and server lifecycle.

use std::sync::Arc;
use tokio::sync::RwLock;
use turboedit_tools::{
    BulkOperationOptions, ExecOptionsArg, FileTools, FileToolsConfig, FindAndReplaceOptions,
    GitCommitOptions, GitDiffOptions, GitResetOptions, GitStashOptions, ListFilesOptions, McpTools,
    PolicyConfig, ProtocolResult, RootResolver,
};
use turbomcp::prelude::*;

type ToolResult = McpResult<Json<serde_json::Value>>;

/// MCP-facing options wrapper. The schema accepts a normal object while the
/// string variant keeps clients that stringify nested arguments working.
#[derive(Debug, Clone, serde::Serialize, turbomcp::schemars::JsonSchema)]
#[schemars(crate = "turbomcp::schemars", inline)]
#[serde(untagged)]
enum ToolOptions<T> {
    Object(T),
    Json(String),
}

impl<'de, T: serde::de::DeserializeOwned> serde::Deserialize<'de> for ToolOptions<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error as _;

        let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
        match value {
            serde_json::Value::String(json) => Ok(Self::Json(json)),
            other => serde_json::from_value(other)
                .map(Self::Object)
                .map_err(|error| D::Error::custom(format!("invalid options object: {error}"))),
        }
    }
}

impl<T: serde::de::DeserializeOwned> ToolOptions<T> {
    fn into_options(self) -> Result<T, serde_json::Error> {
        match self {
            Self::Object(options) => Ok(options),
            Self::Json(json) => serde_json::from_str(&json),
        }
    }
}

/// Convert the CLI-compatible tool result into a structured MCP result.
///
/// `McpError` is not a `std::error::Error`, so policy control-flow errors are
/// transported through the tool layer in [`turboedit_tools::McpProtocolError`].
/// Recover them here so MRTR elicitation can propagate instead of becoming a
/// generic tool failure.
fn protocol_to_mcp(result: ProtocolResult<serde_json::Value>) -> ToolResult {
    match result {
        Ok(value) => Ok(Json(value)),
        Err(error) => match error.downcast::<turboedit_tools::McpProtocolError>() {
            Ok(protocol_error) => Err(protocol_error.0),
            Err(error) => match error.downcast::<turboedit_core::Error>() {
                Ok(core_error) => {
                    let message = core_error.to_string();
                    match *core_error {
                        turboedit_core::Error::ParseError { .. }
                        | turboedit_core::Error::InvalidInput { .. }
                        | turboedit_core::Error::SearchNotFound(_)
                        | turboedit_core::Error::AmbiguousMatch { .. }
                        | turboedit_core::Error::HashMismatch { .. } => {
                            Err(McpError::invalid_params(message))
                        }
                        turboedit_core::Error::PermissionDenied(_) => {
                            Err(McpError::permission_denied(message))
                        }
                        _ => Err(McpError::internal(message)),
                    }
                }
                Err(error) => Err(McpError::internal(error.to_string())),
            },
        },
    }
}

fn parse_typed_options<T: serde::de::DeserializeOwned>(
    options: Option<ToolOptions<T>>,
) -> McpResult<Option<T>> {
    options
        .map(|options| {
            options.into_options().map_err(|error| {
                McpError::invalid_params(format!(
                    "invalid options: expected an object or JSON-encoded object string: {error}"
                ))
            })
        })
        .transpose()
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
    pub fn with_policy(working_dir: impl AsRef<std::path::Path>, policy: PolicyConfig) -> Self {
        let file_tools = FileTools::new(working_dir);
        let mcp_tools = McpTools::with_policy(file_tools, policy);
        Self {
            mcp_tools: Arc::new(RwLock::new(mcp_tools)),
        }
    }

    /// Create a server from an already validated multi-root resolver.
    pub fn with_root_resolver(
        roots: RootResolver,
        allow_runtime_roots: bool,
        policy: PolicyConfig,
    ) -> Self {
        let file_tools = FileTools::with_resolver(
            roots,
            FileToolsConfig {
                allow_runtime_roots,
                ..FileToolsConfig::default()
            },
        );
        let mcp_tools = McpTools::with_policy(file_tools, policy);
        Self {
            mcp_tools: Arc::new(RwLock::new(mcp_tools)),
        }
    }

    /// Create a schema-only server that never opens the persistent snapshot
    /// database. Used by `list-tools` so introspection cannot mutate the
    /// workspace.
    pub fn ephemeral(working_dir: impl AsRef<std::path::Path>) -> Self {
        let file_tools = FileTools::ephemeral(working_dir);
        let mcp_tools = McpTools::with_policy(file_tools, PolicyConfig::default());
        Self {
            mcp_tools: Arc::new(RwLock::new(mcp_tools)),
        }
    }

    /// Create a schema-only server with multiple roots.
    pub fn ephemeral_with_roots(
        roots: Vec<turboedit_tools::NamedRoot>,
        default_root: Option<String>,
    ) -> McpResult<Self> {
        let file_tools = FileTools::ephemeral_with_roots(roots, default_root)
            .map_err(|error| McpError::internal(error.to_string()))?;
        let mcp_tools = McpTools::with_policy(file_tools, PolicyConfig::default());
        Ok(Self {
            mcp_tools: Arc::new(RwLock::new(mcp_tools)),
        })
    }

    /// Create a schema-only server from an existing root resolver.
    pub fn ephemeral_with_root_resolver(roots: RootResolver) -> Self {
        let file_tools = FileTools::ephemeral_with_resolver(roots);
        let mcp_tools = McpTools::with_policy(file_tools, PolicyConfig::default());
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

    async fn tools_for_root(&self, root: Option<&str>) -> McpResult<McpTools> {
        let tools = self.mcp_tools.read().await.clone();
        match root {
            Some(root) => tools
                .for_root(root)
                .map_err(|error| McpError::invalid_params(error.to_string())),
            None => Ok(tools),
        }
    }
}

impl Default for TurboEditServer {
    fn default() -> Self {
        Self::with_cwd().expect("Failed to create default TurboEditServer")
    }
}

#[turbomcp::server(name = "turboedit", version = env!("CARGO_PKG_VERSION"))]
#[allow(non_snake_case)]
impl TurboEditServer {
    /// Read file contents
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Read the complete contents of a file, plus its SHA-256 hash (pass it as expected_hash when editing to prevent conflicting writes). For large files, prefer a line range, head, or tail to avoid loading the whole file."
    )]
    async fn turboedit__read_file(&self, path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.read_file(path).await)
    }

    /// Write file contents
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        description = "Write or overwrite file contents (creates parent directories as needed). Set dry_run=true to preview a unified diff against the current content without writing. When overwriting an existing file, the previous content is saved to the snapshot store and its snapshot_hash is returned so rollback can undo the change."
    )]
    async fn turboedit__write_file(
        &self,
        path: String,
        content: String,
        dry_run: Option<bool>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(
            tools
                .write_file(path, content, dry_run.unwrap_or(false))
                .await,
        )
    }

    /// Edit file using SEARCH/REPLACE blocks
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "Apply targeted edits using SEARCH/REPLACE blocks (safer than full overwrite). `edits` must contain one or more blocks in this exact form:\n<<<<<<< SEARCH\nold text\n=======\nnew text\n>>>>>>> REPLACE\nMultiple blocks are applied in order. The SEARCH text must match uniquely; include surrounding context if it is ambiguous. Set dry_run=true to preview a unified diff without writing. Optional expected_hash (from a read or write) makes the edit fail if the file changed since you read it."
    )]
    async fn turboedit__edit_file(
        &self,
        path: String,
        edits: String,
        expected_hash: Option<String>,
        dry_run: Option<bool>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(
            tools
                .edit_file(path, edits, expected_hash, dry_run.unwrap_or(false))
                .await,
        )
    }

    /// Insert text before a 1-indexed line
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "Insert text before a 1-indexed line in a file (line_count + 1 appends at end of file). Preserves the file's line endings. Use dry_run=true to preview the unified diff, and expected_hash to fail if the file changed since you read it."
    )]
    async fn turboedit__insert_lines(
        &self,
        path: String,
        line: usize,
        content: String,
        expected_hash: Option<String>,
        dry_run: Option<bool>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(
            tools
                .insert_lines(path, line, content, expected_hash, dry_run.unwrap_or(false))
                .await,
        )
    }

    /// Delete file
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        description = "Permanently delete a file (idempotent - succeeds if file doesn't exist)"
    )]
    async fn turboedit__delete_file(&self, path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.delete_file(path).await)
    }

    /// Move or rename file
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "Move or rename a file (creates parent directories as needed)"
    )]
    async fn turboedit__move_file(&self, from: String, to: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.move_file(from, to).await)
    }

    /// Copy file
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        description = "Copy a file to a new location (creates parent directories as needed)"
    )]
    async fn turboedit__copy_file(&self, from: String, to: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.copy_file(from, to).await)
    }

    /// List directory contents
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "List all files and directories in a directory"
    )]
    async fn turboedit__list_directory(&self, path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.list_directory(path).await)
    }

    /// Create directory
    #[tool(
        read_only = false,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Create a directory (creates parent directories as needed)"
    )]
    async fn turboedit__create_directory(&self, path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.create_directory(path).await)
    }

    /// Check if path exists
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Check if a file or directory exists"
    )]
    async fn turboedit__exists(&self, path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.exists(path).await)
    }

    /// Check if path is a file
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Check if a path is a file (not a directory)"
    )]
    async fn turboedit__is_file(&self, path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.is_file(path).await)
    }

    /// Check if path is a directory
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Check if a path is a directory (not a file)"
    )]
    async fn turboedit__is_directory(&self, path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.is_directory(path).await)
    }

    // ==================== History Management Tools ====================

    /// Create a snapshot of file for rollback
    #[tool(
        read_only = false,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Create a snapshot of current file state for rollback capability"
    )]
    async fn turboedit__snapshot(&self, path: String, message: Option<String>) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.snapshot(path, message).await)
    }

    /// Rollback file to a previous snapshot
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        description = "Restore this path using its full snapshot hash or retained mutation hash (old_hash/new_hash)"
    )]
    async fn turboedit__rollback(&self, path: String, hash: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.rollback(path, hash).await)
    }

    /// List all snapshots for a file
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "List all available snapshots for a file"
    )]
    async fn turboedit__list_snapshots(&self, path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.list_snapshots(path).await)
    }

    /// Clear history for a file
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        description = "Clear file history except snapshots referenced by workspace manifests"
    )]
    async fn turboedit__clear_history(&self, path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.clear_history(path).await)
    }

    // ==================== Phase 1: Search, Diff, Stats Tools ====================

    /// Search for pattern in file using SIMD-accelerated stringzilla
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Search for a pattern in a file with SIMD acceleration. Returns all matches with line numbers and context"
    )]
    async fn turboedit__find_in_file(&self, path: String, pattern: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.find_in_file(path, pattern).await)
    }

    /// Generate unified diff between two files
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Generate a unified diff showing differences between two files"
    )]
    async fn turboedit__diff_files(&self, path1: String, path2: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.diff_files(path1, path2).await)
    }

    /// Generate diff between two snapshot versions
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Compare two versions of the same path using full snapshot hashes or retained mutation hashes (old_hash/new_hash)"
    )]
    async fn turboedit__diff_versions(
        &self,
        path: String,
        hash1: String,
        hash2: String,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.diff_versions(path, hash1, hash2).await)
    }

    /// Get file statistics and metadata
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Get file statistics including size, timestamps, and permissions"
    )]
    async fn turboedit__file_stats(&self, path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.file_stats(path).await)
    }

    /// Get directory tree structure
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Generate a tree view of directory structure up to specified depth"
    )]
    async fn turboedit__tree(&self, path: String, max_depth: Option<usize>) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.tree(path, max_depth).await)
    }

    // ==================== Phase 2: Batch and Patch Tools ====================

    /// Batch read multiple files at once
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Read multiple files in a single operation. Returns results for all files with success/failure status"
    )]
    async fn turboedit__batch_read(&self, paths: Vec<String>) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.batch_read(paths).await)
    }

    /// Batch edit/write/delete operations
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "Perform multiple edit/write/delete operations in a single batch. Returns per-operation success/failure details"
    )]
    async fn turboedit__batch_edit(
        &self,
        operations: Vec<turboedit_tools::BatchEditOp>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.batch_edit(operations).await)
    }

    /// Create a patch from new content
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Create a unified diff patch comparing the current file with proposed content"
    )]
    async fn turboedit__create_patch(&self, path: String, new_content: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.create_patch(path, new_content).await)
    }

    /// Apply a patch to a file
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "Apply a unified diff patch to a file"
    )]
    async fn turboedit__apply_patch(&self, path: String, patch: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.apply_patch(path, patch).await)
    }

    // ==================== Phase 3: Merge and Multi-File Search Tools ====================

    /// 3-way merge for concurrent edits
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "Perform 3-way merge using reconcile-text to handle concurrent edits. Use a full snapshot or retained mutation hash from this same path as base_hash. Review the reconciled text for semantic conflicts."
    )]
    async fn turboedit__merge_file(
        &self,
        path: String,
        base_hash: String,
        their_content: String,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.merge_file(path, base_hash, their_content).await)
    }

    /// Search across multiple files in a directory
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Search for pattern across multiple files with SIMD acceleration. Supports glob patterns and depth limits"
    )]
    async fn turboedit__find_in_files(
        &self,
        pattern: String,
        directory: String,
        glob_pattern: Option<String>,
        max_depth: Option<usize>,
    ) -> ToolResult {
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
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Get information about the current working directory including path, permissions, and accessibility"
    )]
    async fn turboedit__get_working_directory(&self) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.get_working_dir().await)
    }

    /// List configured filesystem roots.
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "List named filesystem roots. Use @name/path to address files in a non-default root"
    )]
    async fn turboedit__list_roots(&self) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        let roots = tools.list_roots();
        let result: ProtocolResult<serde_json::Value> = Ok(serde_json::json!({
            "roots": roots,
            "path_syntax": "@root_name/relative/path",
        }));
        protocol_to_mcp(result)
    }

    /// Ask the user to add a folder as a runtime root.
    #[tool(
        read_only = false,
        destructive = false,
        idempotent = false,
        open_world = false,
        description = "Request a new filesystem root. Requires --allow-runtime-roots and interactive user approval via MCP elicitation. The absolute path may be omitted to let the user enter it"
    )]
    async fn turboedit__add_root(
        &self,
        ctx: &CallToolContext,
        name: String,
        path: Option<String>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(
            tools
                .elicit_add_root(ctx, name, path)
                .await
                .map(|root| serde_json::json!({"root": root})),
        )
    }

    /// List all files recursively with filtering
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Recursively list files under a selected root with optional filtering by pattern, file type, and depth. Respects .gitignore by default. root accepts a configured root name, `.`, or an absolute path inside a configured root. options accepts {max_depth, include_hidden, respect_gitignore, file_types, exclude, min_size_bytes, max_size_bytes, offset, limit} or a JSON-encoded object string."
    )]
    async fn turboedit__list_files_recursive(
        &self,
        pattern: Option<String>,
        options: Option<ToolOptions<ListFilesOptions>>,
        root: Option<String>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        let opts = parse_typed_options(options)?;
        protocol_to_mcp(
            tools
                .list_files_for_root(root.as_deref(), pattern, opts)
                .await,
        )
    }

    /// Find and replace text across multiple files
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "Search and replace text across multiple files. options accepts {paths, case_sensitive, whole_word, regex, dry_run, max_files} or a JSON-encoded object string. Set options.dry_run=true to preview matches without writing. root accepts a configured root name, `.`, or an absolute path inside a configured root."
    )]
    async fn turboedit__find_and_replace(
        &self,
        pattern: String,
        replacement: String,
        options: Option<ToolOptions<FindAndReplaceOptions>>,
        root: Option<String>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        let opts = parse_typed_options(options)?;
        protocol_to_mcp(
            tools
                .find_and_replace_for_root(root.as_deref(), pattern, replacement, opts)
                .await,
        )
    }

    /// Create a workspace-wide snapshot
    #[tool(
        read_only = false,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Create a snapshot of all files in the workspace (or filtered subset). Useful for creating save points before major refactoring"
    )]
    async fn turboedit__create_workspace_snapshot(
        &self,
        message: String,
        filters: Option<Vec<String>>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.create_workspace_snapshot(message, filters).await)
    }

    /// Restore a workspace snapshot
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        description = "Restore all files from a workspace snapshot using per-file best-effort rollback. Returns restored_files, per-file errors, success (true when no errors occurred), and workspace_hash."
    )]
    async fn turboedit__restore_workspace_snapshot(&self, workspace_hash: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.restore_workspace_snapshot(workspace_hash).await)
    }

    /// List all workspace snapshots
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "List all workspace snapshots with metadata"
    )]
    async fn turboedit__list_workspace_snapshots(&self) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.list_workspace_snapshots().await)
    }

    /// Get a value from a JSON file using JSONPath
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Query a JSON file using JSONPath syntax (e.g., '$.package.version'). Returns the matching value(s)"
    )]
    async fn turboedit__json_get(&self, path: String, json_path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.json_get(path, json_path).await)
    }

    /// Set a value in a JSON file using a dot/bracket path.
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        description = "Set a value using a dot/bracket path (for example $.server.port or $.items[0].name). Creates intermediate objects/arrays and rewrites canonical pretty JSON"
    )]
    async fn turboedit__json_set(
        &self,
        path: String,
        json_path: String,
        value: serde_json::Value,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.json_set(path, json_path, value).await)
    }

    // ==================== NICE-TO-HAVE TOOLS ====================

    /// Bulk move files matching a pattern
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "Move multiple files matching a glob pattern to a destination directory. Preview first. Either dry_run=true or options.dry_run=true prevents mutation. root accepts a configured name, `.`, or an absolute directory within a configured root. options accepts {dry_run, max_files, create_snapshots} or a JSON-encoded object string."
    )]
    async fn turboedit__bulk_move(
        &self,
        ctx: &CallToolContext,
        pattern: String,
        destination: String,
        dry_run: Option<bool>,
        options: Option<ToolOptions<BulkOperationOptions>>,
        root: Option<String>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        let mut opts = parse_typed_options(options)?.unwrap_or_default();
        if let Some(dry_run) = dry_run {
            opts.dry_run |= dry_run;
        }
        protocol_to_mcp(
            tools
                .bulk_move_for_root(Some(ctx), root.as_deref(), pattern, destination, Some(opts))
                .await,
        )
    }

    /// Bulk delete files matching a pattern
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        description = "Delete multiple files matching a glob pattern. Preview first. Either dry_run=true or options.dry_run=true prevents mutation. root accepts a configured name, `.`, or an absolute directory within a configured root. options accepts {dry_run, max_files, create_snapshots} or a JSON-encoded object string."
    )]
    async fn turboedit__bulk_delete(
        &self,
        ctx: &CallToolContext,
        pattern: String,
        dry_run: Option<bool>,
        options: Option<ToolOptions<BulkOperationOptions>>,
        root: Option<String>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        let mut opts = parse_typed_options(options)?.unwrap_or_default();
        if let Some(dry_run) = dry_run {
            opts.dry_run |= dry_run;
        }
        protocol_to_mcp(
            tools
                .bulk_delete_for_root(Some(ctx), root.as_deref(), pattern, Some(opts))
                .await,
        )
    }

    /// Find large files over a size threshold
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Find all files larger than a specified size threshold. Returns files sorted by size (largest first) with human-readable formatting. root accepts a configured root name, `.`, or an absolute path inside a configured root."
    )]
    async fn turboedit__find_large_files(
        &self,
        size_threshold_bytes: u64,
        root: Option<String>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(
            tools
                .find_large_files_for_root(root.as_deref(), size_threshold_bytes)
                .await,
        )
    }

    /// Find duplicate files based on content hash
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Find all duplicate files in the workspace using BLAKE3 content hashing. Returns groups of duplicates sorted by wasted space. root accepts a configured root name, `.`, or an absolute path inside a configured root."
    )]
    async fn turboedit__find_duplicates(&self, root: Option<String>) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.find_duplicates_for_root(root.as_deref()).await)
    }

    /// Semantic search in code using tree-sitter
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Analyze code file to identify semantic blocks like functions, classes, and structs using tree-sitter. Supports Rust, Python, JS/TS, Go, C#, C++, and Java"
    )]
    async fn turboedit__semantic_search(&self, path: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.semantic_search(path).await)
    }

    /// Merge JSON updates into a file
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = true,
        open_world = false,
        description = "Apply an RFC 7396 JSON Merge Patch to a file. updates may be an object/array or a JSON-encoded object/array string. Objects merge recursively, arrays replace, and null removes a key; scalar updates are rejected."
    )]
    async fn turboedit__json_merge(&self, path: String, updates: serde_json::Value) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.json_merge(path, updates).await)
    }

    /// Get git status for the working directory
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Get git repository status including current branch and file changes. Includes staged and unstaged changes. For Git tools, root accepts a configured name, `.`, or an absolute directory inside a configured root."
    )]
    async fn turboedit__git_status(&self, root: Option<String>) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.git_status_for_root(root.as_deref()).await)
    }

    // ==================== COMMAND EXECUTION ====================

    /// Run an arbitrary command. Routes through the permission policy: common
    /// local build and inspection tools auto-allow, denylisted commands fail
    /// closed, everything else asks the user via MCP elicitation.
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = true,
        description = "Execute a process and capture stdout/stderr. `command` is the executable only (e.g. \"go\"); `argv` is appended directly to it — do NOT repeat the command name in argv. Example: command=\"go\", argv=[\"test\", \"./...\"] runs `go test ./...`. Use options.cwd to select a directory. `options` is an object with optional keys: cwd (string), env (object of string→string), stdin (string), timeout_secs (integer, default 300, max 600), output_cap_bytes (integer, default 1048576, max 10485760). A JSON-encoded string is also accepted for clients that stringify object arguments. Common build/inspection binaries are auto-approved; other commands need user approval. Call health_check to see the effective allowlist/denylist, default policy, and auto_approve setting."
    )]
    async fn turboedit__exec(
        &self,
        ctx: &CallToolContext,
        command: String,
        argv: Vec<String>,
        options: Option<ExecOptionsArg>,
    ) -> ToolResult {
        let opts = options
            .map(ExecOptionsArg::into_options)
            .transpose()
            .map_err(|e| McpError::invalid_params(format!("invalid options: {}", e)))?
            .unwrap_or_default();
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.exec(Some(ctx), command, argv, opts).await)
    }

    /// Locate a binary on PATH. Read-only — never prompts.
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Locate a binary on PATH. Returns its absolute path or `found: false`. Read-only, no permission prompt."
    )]
    async fn turboedit__which(&self, command: String) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.which(command).await)
    }

    /// Snapshot of host OS, shell, PATH, and detected toolchain versions.
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Report OS, architecture, shell, PATH entries, and detected toolchain versions (rustc/cargo/node/python/go/git/docker). Read-only, no permission prompt. Useful at session start to know what's available."
    )]
    async fn turboedit__env_info(&self) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.env_info().await)
    }

    // ==================== PARTIAL READS (large files) ====================

    /// Read a 1-indexed inclusive line range. Memory-efficient.
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Read lines [start_line, end_line] (1-indexed, inclusive) from a file without loading the rest. Use for files too large to read whole."
    )]
    async fn turboedit__read_lines(
        &self,
        path: String,
        start_line: usize,
        end_line: Option<usize>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.read_lines(path, start_line, end_line).await)
    }

    /// First N lines of a file.
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Read the first N lines of a file. Memory-efficient — streams from start."
    )]
    async fn turboedit__head(&self, path: String, lines: usize) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.head(path, lines).await)
    }

    /// Last N lines of a file (efficient — seeks from end).
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Read the last N lines of a file. Memory-efficient — seeks from end. Use for log tails."
    )]
    async fn turboedit__tail(&self, path: String, lines: usize) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.tail(path, lines).await)
    }

    /// Read a byte range from a file.
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Read a byte range [start, end) from a file. `end` defaults to file size. Returns the slice as UTF-8 (lossy at boundaries)."
    )]
    async fn turboedit__read_range(
        &self,
        path: String,
        start: u64,
        end: Option<u64>,
    ) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.read_range(path, start, end).await)
    }

    // ==================== GIT READ TOOLS (no permission) ====================

    /// Generate a unified diff. Read-only.
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Generate `git diff`. Options: paths (limit to specific files), staged (true for `--staged`), base (ref or branch range such as main..feature), context (lines of context). Read-only — no permission prompt."
    )]
    async fn turboedit__git_diff(
        &self,
        options: Option<ToolOptions<GitDiffOptions>>,
        root: Option<String>,
    ) -> ToolResult {
        let opts: GitDiffOptions = parse_typed_options(options)?.unwrap_or_default();
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(tools.git_diff(opts).await)
    }

    /// `git log` — recent commits.
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Recent commits via `git log`. Returns hash, short_hash, author, ISO date, subject. Read-only."
    )]
    async fn turboedit__git_log(
        &self,
        limit: Option<usize>,
        path: Option<String>,
        root: Option<String>,
    ) -> ToolResult {
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(tools.git_log(limit, path).await)
    }

    /// `git show REF` — show a specific commit / object.
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "`git show REF` — full commit message + diff for a single revision. Read-only."
    )]
    async fn turboedit__git_show(&self, reference: String, root: Option<String>) -> ToolResult {
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(tools.git_show(reference).await)
    }

    /// List local & remote branches.
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "List all local & remote branches with current-marker. Read-only."
    )]
    async fn turboedit__git_branch_list(&self, root: Option<String>) -> ToolResult {
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(tools.git_branch_list().await)
    }

    /// `git blame` — line attribution for a file.
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "`git blame` for a path. Optional `line` restricts output to a single line. Read-only."
    )]
    async fn turboedit__git_blame(
        &self,
        path: String,
        line: Option<u32>,
        root: Option<String>,
    ) -> ToolResult {
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(tools.git_blame(path, line).await)
    }

    // ==================== GIT WRITE TOOLS (policy-gated) ====================

    /// `git add` — stage paths.
    #[tool(
        read_only = false,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "`git add PATHS` — stage files. Routes through the permission policy as a GitWrite action."
    )]
    async fn turboedit__git_add(
        &self,
        ctx: &CallToolContext,
        paths: Vec<String>,
        root: Option<String>,
    ) -> ToolResult {
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(tools.git_add(Some(ctx), paths).await)
    }

    /// `git commit -m MESSAGE`. Honors hooks unless options.no_verify=true.
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "`git commit` with message. Options: message (required), all (commit -a), amend, no_verify. Policy-gated. NEVER pass no_verify=true unless the operator explicitly asked."
    )]
    async fn turboedit__git_commit(
        &self,
        ctx: &CallToolContext,
        options: ToolOptions<GitCommitOptions>,
        root: Option<String>,
    ) -> ToolResult {
        let opts: GitCommitOptions = parse_typed_options(Some(options))?.unwrap();
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(tools.git_commit(Some(ctx), opts).await)
    }

    /// `git checkout TARGET` (with optional `-b` create).
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "Switch branches / files. With create=true, creates a new branch (`git checkout -b TARGET`). Policy-gated."
    )]
    async fn turboedit__git_checkout(
        &self,
        ctx: &CallToolContext,
        target: String,
        create: Option<bool>,
        root: Option<String>,
    ) -> ToolResult {
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(
            tools
                .git_checkout(Some(ctx), target, create.unwrap_or(false))
                .await,
        )
    }

    /// `git reset` — soft / mixed / hard, optionally path-scoped.
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "`git reset`. Options: target (default HEAD), mode (soft|mixed|hard), paths (path-scoped reset). Hard resets DESTROY working-tree changes — always policy-gated."
    )]
    async fn turboedit__git_reset(
        &self,
        ctx: &CallToolContext,
        options: Option<ToolOptions<GitResetOptions>>,
        root: Option<String>,
    ) -> ToolResult {
        let opts: GitResetOptions = parse_typed_options(options)?.unwrap_or(GitResetOptions {
            target: None,
            mode: turboedit_tools::GitResetMode::Mixed,
            paths: vec![],
        });
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(tools.git_reset(Some(ctx), opts).await)
    }

    /// Create a branch.
    #[tool(
        read_only = false,
        destructive = false,
        idempotent = false,
        open_world = false,
        description = "Create a branch (`git branch NAME [START_POINT]`). Policy-gated. Does NOT switch — pair with git_checkout if you want that."
    )]
    async fn turboedit__git_branch_create(
        &self,
        ctx: &CallToolContext,
        name: String,
        start_point: Option<String>,
        root: Option<String>,
    ) -> ToolResult {
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(tools.git_branch_create(Some(ctx), name, start_point).await)
    }

    /// Delete a branch.
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "Delete a branch. With force=true uses `-D` (force delete unmerged). Policy-gated."
    )]
    async fn turboedit__git_branch_delete(
        &self,
        ctx: &CallToolContext,
        name: String,
        force: Option<bool>,
        root: Option<String>,
    ) -> ToolResult {
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(
            tools
                .git_branch_delete(Some(ctx), name, force.unwrap_or(false))
                .await,
        )
    }

    /// `git stash` — push/pop/apply/drop/list.
    #[tool(
        read_only = false,
        destructive = true,
        idempotent = false,
        open_world = false,
        description = "`git stash` operations. Options: action (push|pop|apply|drop|list), message (push only), include_untracked (push only). All except list are policy-gated."
    )]
    async fn turboedit__git_stash(
        &self,
        ctx: &CallToolContext,
        options: ToolOptions<GitStashOptions>,
        root: Option<String>,
    ) -> ToolResult {
        let opts: GitStashOptions = parse_typed_options(Some(options))?.unwrap();
        let tools = self.tools_for_root(root.as_deref()).await?;
        protocol_to_mcp(tools.git_stash(Some(ctx), opts).await)
    }

    // ==================== SERVER HEALTH ====================

    /// Effective permission policy
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Get the effective permission policy before running commands: allowlist, denylist, default policy, and auto_approve."
    )]
    async fn turboedit__get_policy(&self) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.get_policy().await)
    }

    /// Health check endpoint
    #[tool(
        read_only = true,
        destructive = false,
        idempotent = true,
        open_world = false,
        description = "Get server health status, configuration, and capabilities. Use for monitoring and diagnostics"
    )]
    async fn turboedit__health_check(&self) -> ToolResult {
        let tools = self.mcp_tools.read().await;
        protocol_to_mcp(tools.health_check().await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_options_schema_lists_supported_keys() {
        let schema = serde_json::to_value(turbomcp::schemars::schema_for!(
            turboedit_tools::ExecOptions
        ))
        .unwrap()
        .to_string();
        for key in ["cwd", "env", "stdin", "timeout_secs", "output_cap_bytes"] {
            assert!(schema.contains(key), "missing {key} in {schema}");
        }
    }

    #[test]
    fn tool_options_schema_accepts_objects_or_json_strings() {
        let schema = serde_json::to_value(turbomcp::schemars::schema_for!(
            ToolOptions<turboedit_tools::FindAndReplaceOptions>
        ))
        .unwrap();
        let variants = schema["anyOf"].as_array().unwrap();
        assert!(variants.iter().any(|variant| variant["type"] == "string"));
        assert!(
            variants
                .iter()
                .any(|variant| variant["$ref"] == "#/$defs/FindAndReplaceOptions")
        );
    }

    #[test]
    fn typed_options_accept_json_encoded_strings() {
        let options: ToolOptions<turboedit_tools::BulkOperationOptions> =
            serde_json::from_value(serde_json::json!({"dry_run": true})).unwrap();
        let options = parse_typed_options(Some(options)).unwrap().unwrap();
        assert!(options.dry_run);

        let options: ToolOptions<turboedit_tools::BulkOperationOptions> =
            serde_json::from_value(serde_json::json!(r#"{"dry_run":true}"#)).unwrap();
        let options = parse_typed_options(Some(options)).unwrap().unwrap();
        assert!(options.dry_run);
    }

    #[test]
    fn options_accept_partial_objects_and_reject_invalid_types() {
        let options: ToolOptions<turboedit_tools::BulkOperationOptions> =
            serde_json::from_value(serde_json::json!({"dry_run": true})).unwrap();
        let options = parse_typed_options(Some(options)).unwrap().unwrap();
        assert!(options.dry_run);

        let error = serde_json::from_value::<ToolOptions<turboedit_tools::BulkOperationOptions>>(
            serde_json::json!({"dry_run": "yes"}),
        )
        .unwrap_err();
        assert!(error.to_string().contains("invalid options object"));

        let error = serde_json::from_value::<ToolOptions<turboedit_tools::BulkOperationOptions>>(
            serde_json::json!({"dry_rn": true}),
        )
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"));

        let error = serde_json::from_value::<ToolOptions<turboedit_tools::ExecOptions>>(
            serde_json::json!({"timeout_secs": 1, "timeotu_secs": 2}),
        )
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"));

        let error = serde_json::from_value::<ToolOptions<turboedit_tools::GitCommitOptions>>(
            serde_json::json!({"message": "test", "no_verfy": true}),
        )
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"));

        let error = serde_json::from_value::<ToolOptions<turboedit_tools::GitDiffOptions>>(
            serde_json::json!({"stagd": true}),
        )
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"));

        let error = serde_json::from_value::<ToolOptions<turboedit_tools::GitResetOptions>>(
            serde_json::json!({"mode": "invalid"}),
        )
        .unwrap_err();
        assert!(error.to_string().contains("invalid options object"));

        let error = serde_json::from_value::<ToolOptions<turboedit_tools::GitStashOptions>>(
            serde_json::json!({"action": "push", "include_untrackd": true}),
        )
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"));

        let error = serde_json::from_value::<turboedit_tools::BatchEditOp>(serde_json::json!({
            "type": "edit",
            "path": "file.txt",
            "edits": "",
            "dry_rn": true
        }))
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"));
    }

    #[tokio::test]
    async fn git_and_batch_tools_expose_typed_schemas_and_reject_bad_params() {
        let dir = tempfile::tempdir().unwrap();
        let server = TurboEditServer::ephemeral(dir.path());
        let list_ctx = ListToolsContext::new(RequestContext::default());
        let listed = server
            .list_tools(&list_ctx, neutral::ListParams::new())
            .await
            .unwrap();
        let by_name: std::collections::BTreeMap<_, _> =
            listed.tools.iter().map(|t| (t.name.as_str(), t)).collect();

        // Check required vs optional options on Git tools and full $defs schemas.
        for (name, def_name, required) in [
            ("turboedit__git_diff", "GitDiffOptions", false),
            ("turboedit__git_commit", "GitCommitOptions", true),
            ("turboedit__git_reset", "GitResetOptions", false),
            ("turboedit__git_stash", "GitStashOptions", true),
        ] {
            let schema = &by_name[name].input_schema;
            let req = schema["required"].as_array().cloned().unwrap_or_default();
            assert_eq!(
                req.iter().any(|v| v == "options"),
                required,
                "{name} required mismatch: {schema}"
            );
            assert!(
                schema["$defs"][def_name].is_object(),
                "missing $defs.{def_name} in {name}: {schema}"
            );
        }

        // BatchEditOp schema must expose insert_lines.
        let batch_schema = by_name["turboedit__batch_edit"].input_schema.to_string();
        assert!(
            batch_schema.contains("insert_lines"),
            "missing insert_lines in batch_edit schema: {batch_schema}"
        );

        // Calling batch_edit with unknown field or malformed op fails with invalid params.
        let call_ctx = CallToolContext::new(RequestContext::default());
        let bad_field = server
            .call_tool(
                &call_ctx,
                neutral::CallToolParams::new(
                    "turboedit__batch_edit",
                    serde_json::json!({
                        "operations": [{"type": "edit", "path": "a.txt", "edits": "", "dry_rn": true}]
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .await;
        assert!(bad_field.is_err() || bad_field.unwrap().is_error);

        let bad_variant = server
            .call_tool(
                &call_ctx,
                neutral::CallToolParams::new(
                    "turboedit__batch_edit",
                    serde_json::json!({
                        "operations": [{"type": "unknown", "path": "a.txt"}]
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .await;
        assert!(bad_variant.is_err() || bad_variant.unwrap().is_error);
    }

    #[test]
    fn server_info_version_matches_cargo_pkg_version() {
        let dir = tempfile::tempdir().unwrap();
        let server = TurboEditServer::ephemeral(dir.path());
        assert_eq!(server.server_info().version, env!("CARGO_PKG_VERSION"));
    }

    #[tokio::test]
    async fn all_tools_declare_explicit_annotations() {
        let dir = tempfile::tempdir().unwrap();
        let server = TurboEditServer::ephemeral(dir.path());
        let ctx = ListToolsContext::new(RequestContext::default());
        let listed = server
            .list_tools(&ctx, neutral::ListParams::new())
            .await
            .unwrap();
        assert_eq!(listed.tools.len(), 65);
        for tool in listed.tools {
            let ann = tool
                .annotations
                .as_ref()
                .unwrap_or_else(|| panic!("missing annotations on {}", tool.name));
            assert!(ann.read_only_hint.is_some(), "{}", tool.name);
            assert!(ann.destructive_hint.is_some(), "{}", tool.name);
            assert!(ann.idempotent_hint.is_some(), "{}", tool.name);
            assert!(ann.open_world_hint.is_some(), "{}", tool.name);
        }
    }
}
