//! MCP tool wrappers with protocol-compatible results
//!
//! This module provides a thin wrapper around FileTools that:
//! - Returns ProtocolResult for MCP server compatibility
//! - Wraps results in StandardResponse for consistent LLM output
//! - Adds timing information
//! - Provides suggested next steps

use crate::file_tools::{
    BatchEditOp, BulkOperationOptions, FileTools, FindAndReplaceOptions, ListFilesOptions,
};
use crate::response::StandardResponse;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use turboedit_core::{Error, compute_hash};

/// Protocol result type for MCP compatibility
pub type ProtocolResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Helper to convert StandardResponse to ProtocolResult
fn wrap_response<T: serde::Serialize>(
    response: StandardResponse<T>,
) -> ProtocolResult<serde_json::Value> {
    Ok(serde_json::to_value(response)?)
}

/// Helper to convert Error to protocol error
fn protocol_err(e: Error) -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(e)
}

/// MCP tools wrapper that provides protocol-compatible output
#[derive(Clone)]
pub struct McpTools {
    tools: Arc<FileTools>,
}

impl McpTools {
    /// Create new MCP tools wrapper from FileTools
    pub fn new(tools: FileTools) -> Self {
        Self {
            tools: Arc::new(tools),
        }
    }

    /// Create from path (convenience method)
    pub fn with_path(working_dir: impl AsRef<Path>) -> Self {
        Self {
            tools: Arc::new(FileTools::new(working_dir)),
        }
    }

    /// Get the underlying FileTools
    pub fn file_tools(&self) -> &FileTools {
        &self.tools
    }

    /// Get working directory
    pub fn working_dir(&self) -> String {
        self.tools.working_dir_string()
    }

    // ==================== Core File Operations ====================

    /// Read file with hash for conflict detection
    pub async fn read_file(&self, path: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.read_file(&path).await {
            Ok(content) => {
                let hash = compute_hash(&content);
                wrap_response(
                    StandardResponse::success(
                        "read_file",
                        serde_json::json!({
                            "path": path,
                            "content": content,
                            "hash": hash,
                            "line_count": content.lines().count(),
                            "char_count": content.chars().count()
                        }),
                        start,
                    )
                    .with_next_steps(vec!["edit_file".to_string()]),
                )
            }
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Write file with automatic directory creation
    pub async fn write_file(
        &self,
        path: String,
        content: String,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.write_file(&path, &content).await {
            Ok(_) => {
                let hash = compute_hash(&content);
                wrap_response(StandardResponse::success(
                    "write_file",
                    serde_json::json!({
                        "path": path,
                        "hash": hash,
                        "bytes_written": content.len()
                    }),
                    start,
                ))
            }
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Edit file using SEARCH/REPLACE blocks with fuzzy matching
    pub async fn edit_file(
        &self,
        path: String,
        edits: String,
        expected_hash: Option<String>,
        dry_run: bool,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self
            .tools
            .edit_file(&path, &edits, expected_hash.as_deref(), dry_run)
            .await
        {
            Ok(result) => {
                let mut response = StandardResponse::success(
                    "edit_file",
                    serde_json::json!({
                        "path": path,
                        "success": result.success,
                        "old_hash": result.old_hash,
                        "new_hash": result.new_hash,
                        "blocks_applied": result.blocks_applied,
                        "total_blocks": result.total_blocks,
                        "match_strategies": result.match_strategies,
                        "diff_preview": result.diff_preview,
                        "dry_run": dry_run
                    }),
                    start,
                );
                if !result.warnings.is_empty() {
                    response = response.with_warnings(result.warnings);
                }
                wrap_response(response.with_next_steps(vec!["read_file".to_string()]))
            }
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Delete file (idempotent - succeeds if file doesn't exist)
    pub async fn delete_file(&self, path: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.delete_file(&path).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "delete_file",
                serde_json::json!({
                    "path": path,
                    "deleted": result.deleted,
                    "already_deleted": result.already_deleted
                }),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Move/rename file
    pub async fn move_file(&self, from: String, to: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.move_file(&from, &to).await {
            Ok(_) => wrap_response(StandardResponse::success(
                "move_file",
                serde_json::json!({"from": from, "to": to}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Copy file
    pub async fn copy_file(&self, from: String, to: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.copy_file(&from, &to).await {
            Ok(_) => wrap_response(StandardResponse::success(
                "copy_file",
                serde_json::json!({"from": from, "to": to}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// List directory contents
    pub async fn list_directory(&self, path: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.list_directory(&path).await {
            Ok(entries) => wrap_response(StandardResponse::success(
                "list_directory",
                serde_json::json!({"path": path, "entries": entries, "count": entries.len()}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Create directory (idempotent - succeeds if already exists)
    pub async fn create_directory(&self, path: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.create_directory(&path).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "create_directory",
                serde_json::json!({
                    "path": path,
                    "created": result.created,
                    "already_exists": result.already_exists
                }),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Check if path exists
    pub async fn exists(&self, path: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.exists(&path).await {
            Ok(exists) => wrap_response(StandardResponse::success(
                "exists",
                serde_json::json!({"path": path, "exists": exists}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Check if path is a file
    pub async fn is_file(&self, path: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.is_file(&path).await {
            Ok(is_file) => wrap_response(StandardResponse::success(
                "is_file",
                serde_json::json!({"path": path, "is_file": is_file}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Check if path is a directory
    pub async fn is_directory(&self, path: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.is_directory(&path).await {
            Ok(is_dir) => wrap_response(StandardResponse::success(
                "is_directory",
                serde_json::json!({"path": path, "is_directory": is_dir}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== History & Snapshots ====================

    /// Create a snapshot for rollback
    pub async fn snapshot(
        &self,
        path: String,
        message: Option<String>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.snapshot(&path, message).await {
            Ok(hash) => wrap_response(
                StandardResponse::success(
                    "snapshot",
                    serde_json::json!({"path": path, "hash": hash}),
                    start,
                )
                .with_next_steps(vec!["rollback".to_string(), "list_snapshots".to_string()]),
            ),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Rollback to a snapshot
    pub async fn rollback(&self, path: String, hash: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.rollback(&path, &hash).await {
            Ok(_) => wrap_response(StandardResponse::success(
                "rollback",
                serde_json::json!({"path": path, "hash": hash, "restored": true}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// List snapshots for a file
    pub async fn list_snapshots(&self, path: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.list_snapshots(&path).await {
            Ok(snapshots) => wrap_response(StandardResponse::success(
                "list_snapshots",
                serde_json::json!({"path": path, "snapshots": serde_json::to_value(&snapshots).unwrap(), "count": snapshots.len()}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Clear history for a file
    pub async fn clear_history(&self, path: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.clear_history(&path).await {
            Ok(_) => wrap_response(StandardResponse::success(
                "clear_history",
                serde_json::json!({"path": path, "cleared": true}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Search Operations ====================

    /// Search for pattern in a single file
    pub async fn find_in_file(
        &self,
        path: String,
        pattern: String,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.find_in_file(&path, &pattern).await {
            Ok(results) => wrap_response(StandardResponse::success(
                "find_in_file",
                serde_json::json!({"path": path, "pattern": pattern, "matches": serde_json::to_value(&results).unwrap(), "count": results.len()}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Search for pattern in files
    pub async fn find_in_files(
        &self,
        pattern: String,
        directory: Option<String>,
        glob_pattern: Option<String>,
        max_depth: Option<usize>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        let dir = directory.as_deref().unwrap_or(".");
        match self
            .tools
            .find_in_files(&pattern, dir, glob_pattern, max_depth)
            .await
        {
            Ok(results) => wrap_response(StandardResponse::success(
                "find_in_files",
                serde_json::json!({"pattern": pattern, "matches": serde_json::to_value(&results).unwrap(), "count": results.len()}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Diff & Patch Operations ====================

    /// Create a diff between two files
    pub async fn diff_files(
        &self,
        path1: String,
        path2: String,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.diff_files(&path1, &path2).await {
            Ok(diff) => wrap_response(StandardResponse::success(
                "diff_files",
                serde_json::json!({"path1": path1, "path2": path2, "diff": diff}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Diff between two versions of a file
    pub async fn diff_versions(
        &self,
        path: String,
        hash1: String,
        hash2: String,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.diff_versions(&path, &hash1, &hash2).await {
            Ok(diff) => wrap_response(StandardResponse::success(
                "diff_versions",
                serde_json::json!({"path": path, "hash1": hash1, "hash2": hash2, "diff": diff}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Create a unified diff patch
    pub async fn create_patch(
        &self,
        path: String,
        new_content: String,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.create_patch(&path, &new_content).await {
            Ok(patch) => wrap_response(StandardResponse::success(
                "create_patch",
                serde_json::json!({"path": path, "patch": patch}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Apply a unified diff patch
    pub async fn apply_patch(
        &self,
        path: String,
        patch: String,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.apply_patch(&path, &patch).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "apply_patch",
                serde_json::to_value(&result).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Three-way merge
    pub async fn merge_file(
        &self,
        path: String,
        base_hash: String,
        their_content: String,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self
            .tools
            .merge_file(&path, &base_hash, &their_content)
            .await
        {
            Ok(result) => wrap_response(StandardResponse::success(
                "merge_file",
                serde_json::to_value(&result).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// List files matching pattern
    pub async fn list_files(
        &self,
        pattern: Option<String>,
        options: Option<ListFilesOptions>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self
            .tools
            .list_files_recursive(pattern.clone(), options)
            .await
        {
            Ok(files) => wrap_response(StandardResponse::success(
                "list_files",
                serde_json::json!({"pattern": pattern, "files": files, "count": files.len()}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Find and replace in files
    pub async fn find_and_replace(
        &self,
        pattern: String,
        replacement: String,
        options: Option<FindAndReplaceOptions>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self
            .tools
            .find_and_replace(pattern, replacement, options)
            .await
        {
            Ok(result) => wrap_response(StandardResponse::success(
                "find_and_replace",
                serde_json::to_value(&result).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Batch Operations ====================

    /// Read multiple files
    pub async fn batch_read(&self, paths: Vec<String>) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.batch_read(paths).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "batch_read",
                serde_json::to_value(&result).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Edit multiple files
    pub async fn batch_edit(
        &self,
        operations: Vec<BatchEditOp>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.batch_edit(operations).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "batch_edit",
                serde_json::to_value(&result).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== File Stats ====================

    /// Get file statistics
    pub async fn file_stats(&self, path: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.file_stats(&path).await {
            Ok(stats) => wrap_response(StandardResponse::success(
                "file_stats",
                serde_json::to_value(&stats).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Get directory tree
    pub async fn tree(
        &self,
        path: String,
        depth: Option<usize>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.tree(&path, depth).await {
            Ok(tree) => wrap_response(StandardResponse::success(
                "tree",
                serde_json::to_value(&tree).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Git Integration ====================

    /// Get git status
    pub async fn git_status(&self) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.git_status().await {
            Ok(status) => wrap_response(StandardResponse::success(
                "git_status",
                serde_json::to_value(&status).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Workspace Snapshots ====================

    /// Create workspace-wide snapshot
    pub async fn create_workspace_snapshot(
        &self,
        message: String,
        filters: Option<Vec<String>>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.create_workspace_snapshot(message, filters).await {
            Ok(snapshot) => wrap_response(
                StandardResponse::success(
                    "create_workspace_snapshot",
                    serde_json::to_value(&snapshot).unwrap(),
                    start,
                )
                .with_next_steps(vec![
                    "restore_workspace_snapshot".to_string(),
                    "list_workspace_snapshots".to_string(),
                ]),
            ),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Restore workspace snapshot
    pub async fn restore_workspace_snapshot(
        &self,
        workspace_hash: String,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.restore_workspace_snapshot(workspace_hash).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "restore_workspace_snapshot",
                result,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// List workspace snapshots
    pub async fn list_workspace_snapshots(&self) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.list_workspace_snapshots().await {
            Ok(snapshots) => wrap_response(StandardResponse::success(
                "list_workspace_snapshots",
                serde_json::json!({"snapshots": snapshots, "count": snapshots.len()}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Working Directory ====================

    /// Get working directory info
    pub async fn get_working_dir(&self) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.get_working_directory().await {
            Ok(info) => wrap_response(StandardResponse::success(
                "get_working_dir",
                serde_json::to_value(&info).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== JSON Operations ====================

    /// Get JSON value at path
    pub async fn json_get(
        &self,
        path: String,
        json_path: String,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.json_get(path, json_path).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "json_get",
                serde_json::to_value(&result).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Set JSON value at path
    pub async fn json_set(
        &self,
        path: String,
        json_path: String,
        value: serde_json::Value,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.json_set(path, json_path, value).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "json_set",
                serde_json::to_value(&result).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Merge JSON values
    pub async fn json_merge(
        &self,
        path: String,
        updates: serde_json::Value,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.json_merge(path, updates).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "json_merge",
                serde_json::to_value(&result).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Bulk Operations ====================

    /// Bulk move files
    pub async fn bulk_move(
        &self,
        pattern: String,
        destination: String,
        options: Option<BulkOperationOptions>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.bulk_move(pattern, destination, options).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "bulk_move",
                serde_json::to_value(&result).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Bulk delete files
    pub async fn bulk_delete(
        &self,
        pattern: String,
        options: Option<BulkOperationOptions>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.bulk_delete(pattern, options).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "bulk_delete",
                serde_json::to_value(&result).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== File Analysis ====================

    /// Find large files
    pub async fn find_large_files(
        &self,
        size_threshold_bytes: u64,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.find_large_files(size_threshold_bytes).await {
            Ok(files) => wrap_response(StandardResponse::success(
                "find_large_files",
                serde_json::json!({"files": files, "count": files.len(), "threshold_bytes": size_threshold_bytes}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Find duplicate files
    pub async fn find_duplicates(&self) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.find_duplicates().await {
            Ok(result) => wrap_response(StandardResponse::success(
                "find_duplicates",
                serde_json::to_value(&result).unwrap(),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Semantic search in file using tree-sitter
    pub async fn semantic_search(&self, path: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        let content = self.tools.read_file(&path).await.map_err(protocol_err)?;
        let ext = Path::new(&path)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("");

        let engine = crate::semantic::SemanticEngine::new();
        match engine.analyze(&content, ext) {
            Ok(items) => {
                let items_value = serde_json::to_value(&items)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
                wrap_response(StandardResponse::success(
                    "semantic_search",
                    serde_json::json!({
                        "path": path,
                        "extension": ext,
                        "items": items_value,
                        "count": items.len()
                    }),
                    start,
                ))
            }
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Health Check ====================

    /// Health check endpoint - returns server status and configuration
    pub async fn health_check(&self) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        let config = self.tools.config();
        let snapshot_status = match self.tools.snapshot_store_status() {
            crate::file_tools::SnapshotStoreStatus::Persistent(path) => {
                serde_json::json!({"type": "persistent", "path": path.display().to_string()})
            }
            crate::file_tools::SnapshotStoreStatus::InMemory(reason) => {
                serde_json::json!({"type": "in_memory", "reason": reason})
            }
            crate::file_tools::SnapshotStoreStatus::Disabled => {
                serde_json::json!({"type": "disabled"})
            }
        };

        // Get metrics summary if available
        let metrics_status = crate::metrics::get_metrics()
            .map(|m| {
                serde_json::to_value(crate::metrics::MetricsSummary::from_metrics(m))
                    .unwrap_or_default()
            })
            .unwrap_or_else(|| {
                serde_json::to_value(crate::metrics::MetricsSummary::unavailable())
                    .unwrap_or_default()
            });

        wrap_response(StandardResponse::success(
            "health_check",
            serde_json::json!({
                "status": "healthy",
                "version": env!("CARGO_PKG_VERSION"),
                "working_directory": self.tools.working_dir_string(),
                "snapshot_store": snapshot_status,
                "metrics": metrics_status,
                "config": {
                    "max_file_size_bytes": config.max_file_size,
                    "max_batch_files": config.max_batch_files,
                    "max_depth": config.max_depth,
                    "rate_limit_per_second": config.rate_limit_per_second,
                    "sqlite_wal_mode": config.sqlite_wal_mode,
                    "request_timeout_secs": config.request_timeout_secs
                },
                "capabilities": [
                    "file_operations",
                    "search_simd",
                    "edit_fuzzy_matching",
                    "persistent_snapshots",
                    "workspace_snapshots",
                    "3way_merge",
                    "git_integration",
                    "json_operations",
                    "bulk_operations",
                    "rate_limiting",
                    "idempotent_operations",
                    "opentelemetry_metrics"
                ]
            }),
            start,
        ))
    }
}
