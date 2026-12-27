//! MCP tool wrappers with protocol-compatible results
//!
//! This module provides a thin wrapper around FileTools that:
//! - Returns ProtocolResult for MCP server compatibility
//! - Wraps results in StandardResponse for consistent LLM output
//! - Adds timing information
//! - Provides suggested next steps

use crate::command_tools::{CommandTools, ExecOptions};
use crate::file_tools::{
    BatchEditOp, BulkOperationOptions, FileTools, FindAndReplaceOptions, ListFilesOptions,
};
use crate::git_tools::{
    GitCommitOptions, GitDiffOptions, GitResetOptions, GitStashOptions, GitTools,
};
use crate::policy::{Action, McpProtocolError, PermissionDecision, PolicyConfig, PolicyEngine};
use crate::response::StandardResponse;
use crate::roots::{AccessMode, RootInfo};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use turboedit_core::{Error, compute_hash};
use turbomcp::neutral::{ElicitAction, ElicitParams};
use turbomcp::prelude::CallToolContext;

/// Protocol result type for MCP compatibility
pub type ProtocolResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Helper to convert StandardResponse to ProtocolResult
fn wrap_response<T: serde::Serialize>(
    response: StandardResponse<T>,
) -> ProtocolResult<serde_json::Value> {
    let mut value = serde_json::to_value(response)?;
    // Some tools return structured failure details in an otherwise valid response.
    let data = &value["data"];
    if data["success"] == false
        || data["summary"]["failed"].as_u64().is_some_and(|n| n > 0)
        || (value["operation"] == "exec" && data["exit_code"] != 0)
    {
        value["success"] = false.into();
    }
    Ok(value)
}

/// Helper to convert Error to protocol error
fn protocol_err(e: Error) -> Box<dyn std::error::Error + Send + Sync> {
    match e {
        Error::External(inner) => inner,
        other => Box::new(other),
    }
}

/// MCP tools wrapper that provides protocol-compatible output
#[derive(Clone)]
pub struct McpTools {
    tools: Arc<FileTools>,
    commands: CommandTools,
    git: GitTools,
    policy: Arc<PolicyEngine>,
}

impl McpTools {
    /// Create new MCP tools wrapper from FileTools (default policy).
    pub fn new(tools: FileTools) -> Self {
        Self::with_policy(tools, PolicyConfig::default())
    }

    /// Create with a specific policy configuration.
    pub fn with_policy(tools: FileTools, policy_cfg: PolicyConfig) -> Self {
        let roots = tools.root_resolver().clone();
        let policy = Arc::new(PolicyEngine::new(match roots.access() {
            Some(AccessMode::AllowAll) => PolicyConfig {
                auto_approve: true,
                ..PolicyConfig::default()
            },
            Some(mode) => PolicyConfig {
                default: crate::DefaultPolicy::Deny,
                allowlist: if mode == AccessMode::ReadWrite {
                    vec!["bulk_move".into(), "bulk_delete".into()]
                } else {
                    Vec::new()
                },
                ..PolicyConfig::default()
            },
            None => policy_cfg,
        }));
        let commands = CommandTools::with_roots(roots.clone(), policy.clone());
        let git = GitTools::with_roots(roots, policy.clone());
        Self {
            tools: Arc::new(tools),
            commands,
            git,
            policy,
        }
    }

    /// Create from path (convenience method)
    pub fn with_path(working_dir: impl AsRef<Path>) -> Self {
        Self::new(FileTools::new(working_dir))
    }

    /// Get the underlying FileTools
    pub fn file_tools(&self) -> &FileTools {
        &self.tools
    }

    /// Get the command toolkit (exec / which / env_info).
    pub fn command_tools(&self) -> &CommandTools {
        &self.commands
    }

    /// Get the git toolkit (read & write).
    pub fn git_tools(&self) -> &GitTools {
        &self.git
    }

    /// Get the policy engine (for runtime config tweaks / inspection).
    pub fn policy(&self) -> &PolicyEngine {
        &self.policy
    }

    /// Get working directory
    pub fn working_dir(&self) -> String {
        self.tools.working_dir_string()
    }

    /// Clone the toolkit with git operations scoped to one root.
    pub fn for_root(&self, root: &str) -> ProtocolResult<Self> {
        let mut clone = self.clone();
        clone.git = self.git.for_root(root).map_err(protocol_err)?;
        Ok(clone)
    }

    /// List configured roots.
    pub fn list_roots(&self) -> Vec<RootInfo> {
        self.tools.roots()
    }

    /// Add a root when the operator enabled runtime root management.
    pub fn add_root(&self, name: String, path: String) -> ProtocolResult<RootInfo> {
        if !self.tools.config().allow_runtime_roots {
            return Err(protocol_err(Error::InvalidInput {
                message:
                    "Runtime root management is disabled; start the server with --allow-runtime-roots"
                        .to_string(),
            }));
        }
        if !Path::new(&path).is_absolute() {
            return Err(protocol_err(Error::InvalidInput {
                message: "Runtime root paths must be absolute".to_string(),
            }));
        }
        self.tools
            .root_resolver()
            .validate_new_root_name(&name)
            .map_err(protocol_err)?;
        self.tools.add_root(name, path).map_err(protocol_err)
    }

    /// Ask the user through MCP elicitation to add a root. No filesystem
    /// access is expanded until the user accepts.
    pub async fn elicit_add_root(
        &self,
        ctx: &CallToolContext,
        name: String,
        path: Option<String>,
    ) -> ProtocolResult<RootInfo> {
        if !self.tools.config().allow_runtime_roots {
            return Err(protocol_err(Error::InvalidInput {
                message:
                    "Runtime root management is disabled; start the server with --allow-runtime-roots"
                        .to_string(),
            }));
        }
        self.tools
            .root_resolver()
            .validate_new_root_name(&name)
            .map_err(protocol_err)?;

        let canonical = match path {
            Some(path) => {
                if !Path::new(&path).is_absolute() {
                    return Err(protocol_err(Error::InvalidInput {
                        message: "Runtime root paths must be absolute".to_string(),
                    }));
                }
                crate::roots::RootResolver::canonicalize_directory(&name, Path::new(&path))
                    .map_err(protocol_err)?
            }
            None => {
                let entered = self.elicit_root_path(ctx, &name).await?;
                if !Path::new(&entered).is_absolute() {
                    return Err(protocol_err(Error::InvalidInput {
                        message: "Runtime root paths must be absolute".to_string(),
                    }));
                }
                crate::roots::RootResolver::canonicalize_directory(&name, Path::new(&entered))
                    .map_err(protocol_err)?
            }
        };

        if !self.confirm_add_root(ctx, &name, &canonical).await? {
            return Err(protocol_err(Error::InvalidInput {
                message: "User did not approve adding the filesystem root".to_string(),
            }));
        }

        self.tools
            .add_approved_root(name, &canonical)
            .map_err(protocol_err)
    }

    async fn elicit_root_path(&self, ctx: &CallToolContext, name: &str) -> ProtocolResult<String> {
        let message = format!(
            "Choose a local directory for TurboEdit root `{name}`. The server receives only the path you enter."
        );
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "title": "Directory path",
                    "description": "Absolute path to a directory on the TurboEdit host"
                }
            },
            "required": ["path"]
        });
        let outcome = ctx
            .client
            .elicit("turboedit.add_root", ElicitParams::new(message, schema))
            .await
            .map_err(|error| {
                Box::new(McpProtocolError(error)) as Box<dyn std::error::Error + Send + Sync>
            })?;

        let path = match outcome.action {
            ElicitAction::Accept => outcome
                .content
                .get("path")
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(str::to_string),
            ElicitAction::Decline | ElicitAction::Cancel => None,
        };
        path.ok_or_else(|| {
            protocol_err(Error::InvalidInput {
                message: "User did not approve adding the filesystem root".to_string(),
            })
        })
    }

    async fn confirm_add_root(
        &self,
        ctx: &CallToolContext,
        name: &str,
        canonical: &Path,
    ) -> ProtocolResult<bool> {
        let message = format!(
            "TurboEdit requests access to filesystem root `{name}` at `{}`. Approve?",
            canonical.display()
        );
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "approve": {
                    "type": "boolean",
                    "title": "Approve",
                    "description": "Allow this directory to be added as a TurboEdit root?"
                }
            },
            "required": ["approve"]
        });
        let outcome = ctx
            .client
            .elicit("turboedit.add_root", ElicitParams::new(message, schema))
            .await
            .map_err(|error| {
                Box::new(McpProtocolError(error)) as Box<dyn std::error::Error + Send + Sync>
            })?;

        Ok(matches!(&outcome.action, ElicitAction::Accept)
            && outcome
                .content
                .get("approve")
                .and_then(|value| value.as_bool())
                .unwrap_or(false))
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

    /// Write file with automatic directory creation.
    ///
    /// Overwrites are recoverable: when the destination exists, its current
    /// content is saved to the snapshot store before writing. Pass
    /// `dry_run = true` to preview the unified diff without touching disk.
    pub async fn write_file(
        &self,
        path: String,
        content: String,
        dry_run: bool,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        if !dry_run {
            self.tools
                .root_resolver()
                .require_write()
                .map_err(protocol_err)?;
        }
        self.tools
            .check_write_size(content.len())
            .map_err(protocol_err)?;
        let new_hash = compute_hash(&content);
        if dry_run {
            let previous = match self.tools.read_file(&path).await {
                Ok(content) => Some(content),
                Err(Error::FileNotFound(_)) => None,
                Err(e) => return Err(protocol_err(e)),
            };
            let previous_hash = previous.as_deref().map(compute_hash);
            let diff_preview = previous
                .as_deref()
                .map(|old| diffy::create_patch(old, &content).to_string());

            return wrap_response(
                StandardResponse::success(
                    "write_file",
                    serde_json::json!({
                        "path": path,
                        "hash": new_hash,
                        "bytes_written": content.len(),
                        "dry_run": true,
                        "overwritten_existing": previous.is_some(),
                        "previous_hash": previous_hash,
                        "diff_preview": diff_preview,
                        "rollback_hint": "Dry run only: no file was written. Call write_file with dry_run=false to apply."
                    }),
                    start,
                )
                .with_next_steps(vec!["write_file".to_string()]),
            );
        }

        // Snapshot directly so the overwrite happy path avoids a redundant read_file call.
        let (overwritten_existing, previous_hash, snapshot_hash, snapshot_error) = match self
            .tools
            .snapshot(&path, Some("Before write_file overwrite".to_string()))
            .await
        {
            Ok(hash) => (true, Some(hash.clone()), Some(hash), None),
            Err(Error::FileNotFound(_)) => (false, None, None, None),
            Err(error) => match self.tools.read_file(&path).await {
                Ok(prev) => (
                    true,
                    Some(compute_hash(&prev)),
                    None,
                    Some(error.to_string()),
                ),
                Err(Error::FileNotFound(_)) => (false, None, None, None),
                Err(read_err) => return Err(protocol_err(read_err)),
            },
        };

        match self.tools.write_file(&path, &content).await {
            Ok(_) => {
                let rollback_hint = match (&snapshot_hash, &snapshot_error) {
                    (Some(hash), _) => format!(
                        "Previous content saved as snapshot {}. Call rollback with this hash to undo.",
                        hash
                    ),
                    (None, Some(error)) => format!(
                        "Previous content could not be snapshotted ({}); the overwrite proceeded without an automatic rollback point.",
                        error
                    ),
                    (None, None) => {
                        "New file written; there was no previous content to snapshot.".to_string()
                    }
                };
                let mut response = StandardResponse::success(
                    "write_file",
                    serde_json::json!({
                        "path": path,
                        "hash": new_hash,
                        "bytes_written": content.len(),
                        "dry_run": false,
                        "overwritten_existing": overwritten_existing,
                        "previous_hash": previous_hash,
                        "snapshot_hash": snapshot_hash,
                        "snapshot_error": snapshot_error,
                        "rollback_hint": rollback_hint
                    }),
                    start,
                );
                if let Some(error) = &snapshot_error {
                    response = response.with_warning(format!(
                        "Automatic pre-overwrite snapshot failed: {}",
                        error
                    ));
                }
                wrap_response(
                    response.with_next_steps(vec!["read_file".to_string(), "rollback".to_string()]),
                )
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

    /// Insert text before a 1-indexed line.
    pub async fn insert_lines(
        &self,
        path: String,
        line: usize,
        content: String,
        expected_hash: Option<String>,
        dry_run: bool,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self
            .tools
            .insert_lines(&path, line, &content, expected_hash.as_deref(), dry_run)
            .await
        {
            Ok(result) => wrap_response(
                StandardResponse::success(
                    "insert_lines",
                    serde_json::json!({
                        "path": path,
                        "line": line,
                        "success": result.success,
                        "old_hash": result.old_hash,
                        "new_hash": result.new_hash,
                        "diff_preview": result.diff_preview,
                        "dry_run": dry_run
                    }),
                    start,
                )
                .with_next_steps(vec!["read_file".to_string()]),
            ),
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
                serde_json::json!({"path": path, "snapshots": serde_json::to_value(&snapshots)?, "count": snapshots.len()}),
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
                serde_json::json!({"path": path, "pattern": pattern, "matches": serde_json::to_value(&results)?, "count": results.len()}),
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
                serde_json::json!({"pattern": pattern, "matches": serde_json::to_value(&results)?, "count": results.len()}),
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
                serde_json::to_value(&result)?,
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
                serde_json::to_value(&result)?,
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
        self.list_files_for_root(None, pattern, options).await
    }

    /// List files under a selected root.
    pub async fn list_files_for_root(
        &self,
        root: Option<&str>,
        pattern: Option<String>,
        options: Option<ListFilesOptions>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self
            .tools
            .list_files_recursive_for_root(root, pattern.clone(), options)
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
        self.find_and_replace_for_root(None, pattern, replacement, options)
            .await
    }

    /// Find and replace in files under a selected root.
    pub async fn find_and_replace_for_root(
        &self,
        root: Option<&str>,
        pattern: String,
        replacement: String,
        options: Option<FindAndReplaceOptions>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self
            .tools
            .find_and_replace_for_root(root, pattern, replacement, options)
            .await
        {
            Ok(result) => wrap_response(StandardResponse::success(
                "find_and_replace",
                serde_json::to_value(&result)?,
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
                serde_json::to_value(&result)?,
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
                serde_json::to_value(&result)?,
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
                serde_json::to_value(&stats)?,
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
                serde_json::to_value(&tree)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Git Integration ====================

    /// Get git status
    pub async fn git_status(&self) -> ProtocolResult<serde_json::Value> {
        self.git_status_for_root(None).await
    }

    /// Get git status for a selected root.
    pub async fn git_status_for_root(
        &self,
        root: Option<&str>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.git_status_for_root(root).await {
            Ok(status) => wrap_response(StandardResponse::success(
                "git_status",
                serde_json::to_value(&status)?,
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
                    serde_json::to_value(&snapshot)?,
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
                serde_json::to_value(&info)?,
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
                serde_json::to_value(&result)?,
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
                serde_json::to_value(&result)?,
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
                serde_json::to_value(&result)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Bulk Operations ====================

    /// Bulk move files
    pub async fn bulk_move(
        &self,
        ctx: Option<&CallToolContext>,
        pattern: String,
        destination: String,
        options: Option<BulkOperationOptions>,
    ) -> ProtocolResult<serde_json::Value> {
        self.bulk_move_for_root(ctx, None, pattern, destination, options)
            .await
    }

    /// Bulk move files under a selected root.
    pub async fn bulk_move_for_root(
        &self,
        ctx: Option<&CallToolContext>,
        root: Option<&str>,
        pattern: String,
        destination: String,
        options: Option<BulkOperationOptions>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        let opts = options.unwrap_or_default();
        let plan = self
            .tools
            .plan_bulk(root, pattern.clone(), Some(destination.clone()), &opts)
            .await
            .map_err(protocol_err)?;
        if !opts.dry_run {
            let count = plan.len();
            let pattern = format!("{} (root {})", pattern, root.unwrap_or("."));
            let action = Action::BulkMove {
                pattern: pattern.clone(),
                destination: destination.clone(),
                count,
            };
            match self.policy.check(ctx, &action).await {
                Ok(PermissionDecision::Allow) => {}
                Ok(PermissionDecision::Deny(reason)) => {
                    return Err(protocol_err(Error::Other(format!(
                        "Permission denied for bulk_move: {}",
                        reason
                    ))));
                }
                Err(e) => return Err(Box::new(McpProtocolError(e))),
            }
        }
        match self.tools.apply_bulk(plan, &opts).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "bulk_move",
                serde_json::to_value(&result)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Bulk delete files
    pub async fn bulk_delete(
        &self,
        ctx: Option<&CallToolContext>,
        pattern: String,
        options: Option<BulkOperationOptions>,
    ) -> ProtocolResult<serde_json::Value> {
        self.bulk_delete_for_root(ctx, None, pattern, options).await
    }

    /// Bulk delete files under a selected root.
    pub async fn bulk_delete_for_root(
        &self,
        ctx: Option<&CallToolContext>,
        root: Option<&str>,
        pattern: String,
        options: Option<BulkOperationOptions>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        let opts = options.unwrap_or_default();
        let plan = self
            .tools
            .plan_bulk(root, pattern.clone(), None, &opts)
            .await
            .map_err(protocol_err)?;
        if !opts.dry_run {
            let count = plan.len();
            let pattern = format!("{} (root {})", pattern, root.unwrap_or("."));
            let action = Action::BulkDelete {
                pattern: pattern.clone(),
                count,
            };
            match self.policy.check(ctx, &action).await {
                Ok(PermissionDecision::Allow) => {}
                Ok(PermissionDecision::Deny(reason)) => {
                    return Err(protocol_err(Error::Other(format!(
                        "Permission denied for bulk_delete: {}",
                        reason
                    ))));
                }
                Err(e) => return Err(Box::new(McpProtocolError(e))),
            }
        }
        match self.tools.apply_bulk(plan, &opts).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "bulk_delete",
                serde_json::to_value(&result)?,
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
        self.find_large_files_for_root(None, size_threshold_bytes)
            .await
    }

    /// Find large files under a selected root.
    pub async fn find_large_files_for_root(
        &self,
        root: Option<&str>,
        size_threshold_bytes: u64,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self
            .tools
            .find_large_files_for_root(root, size_threshold_bytes)
            .await
        {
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
        self.find_duplicates_for_root(None).await
    }

    /// Find duplicate files under a selected root.
    pub async fn find_duplicates_for_root(
        &self,
        root: Option<&str>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.tools.find_duplicates_for_root(root).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "find_duplicates",
                serde_json::to_value(&result)?,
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

    fn effective_policy(&self) -> serde_json::Value {
        let mut policy = serde_json::to_value(self.policy.snapshot()).unwrap_or_default();
        if let Some(access) = self.tools.root_resolver().access() {
            policy["access"] = serde_json::json!(access);
        }
        policy
    }

    /// Effective permission policy, including allow/deny rules and defaults.
    pub async fn get_policy(&self) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        wrap_response(StandardResponse::success(
            "get_policy",
            serde_json::json!({
                "policy": self.effective_policy()
            }),
            start,
        ))
    }

    /// Health check endpoint - returns server status and configuration
    pub async fn health_check(&self) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        let config = self.tools.config();
        let snapshot_store = self.tools.snapshot_store_status();
        let persistent_snapshots = matches!(
            &snapshot_store,
            crate::file_tools::SnapshotStoreStatus::Persistent(_)
        );
        let snapshot_status = match snapshot_store {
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
        let metrics_enabled = crate::metrics::get_metrics().is_some();
        let mut capabilities = vec![
            "file_operations",
            "search_simd",
            "edit_fuzzy_matching",
            "3way_merge",
            "json_operations",
            "bulk_operations",
            "rate_limiting",
            "permission_policy",
        ];
        let roots = self.tools.root_resolver();
        if roots.permits_processes() {
            capabilities.extend([
                "git_integration",
                "command_execution",
                "elicitation_prompts",
            ]);
        }
        if persistent_snapshots {
            capabilities.push("persistent_snapshots");
            capabilities.push("workspace_snapshots");
        }
        if metrics_enabled {
            capabilities.push("opentelemetry_metrics");
        }
        if config.allow_runtime_roots {
            capabilities.push("runtime_roots");
        }

        wrap_response(StandardResponse::success(
            "health_check",
            serde_json::json!({
                "status": if persistent_snapshots || roots.read_only() { "healthy" } else { "degraded" },
                "version": env!("CARGO_PKG_VERSION"),
                "working_directory": self.tools.working_dir_string(),
                "roots": self.tools.roots(),
                "snapshot_store": snapshot_status,
                "metrics": metrics_status,
                "config": {
                    "max_file_size_bytes": config.max_file_size,
                    "max_batch_files": config.max_batch_files,
                    "max_depth": config.max_depth,
                    "rate_limit_per_second": config.rate_limit_per_second,
                    "sqlite_wal_mode": config.sqlite_wal_mode,
                    "edit_timeout_ms": config.edit_timeout_ms
                },
                "capabilities": capabilities,
                "policy": self.effective_policy()
            }),
            start,
        ))
    }

    // ==================== Command Execution ====================

    /// Spawn a process. Routes through the policy engine — when a session
    /// is attached, the user is asked via elicitation; otherwise the
    /// allow/deny lists decide.
    pub async fn exec(
        &self,
        ctx: Option<&CallToolContext>,
        command: String,
        args: Vec<String>,
        opts: ExecOptions,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.commands.exec(ctx, command, args, opts).await {
            Ok(result) => wrap_response(StandardResponse::success(
                "exec",
                serde_json::to_value(&result)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Locate a binary on PATH. Read-only — no permission check.
    pub async fn which(&self, command: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        let r = self.commands.which(&command);
        wrap_response(StandardResponse::success(
            "which",
            serde_json::to_value(&r)
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
            start,
        ))
    }

    /// Snapshot of host environment (OS, shell, PATH, toolchain versions).
    pub async fn env_info(&self) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        let info = self.commands.env_info().await;
        wrap_response(StandardResponse::success(
            "env_info",
            serde_json::to_value(&info)
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
            start,
        ))
    }

    // ==================== Partial reads (large files) ====================

    /// Read a byte range `[start, end)`. Useful for sampling huge files
    /// without loading the whole thing.
    pub async fn read_range(
        &self,
        path: String,
        start: u64,
        end: Option<u64>,
    ) -> ProtocolResult<serde_json::Value> {
        let started = Instant::now();
        match self.tools.read_file_range(&path, start, end).await {
            Ok(r) => wrap_response(StandardResponse::success(
                "read_range",
                serde_json::json!({
                    "path": path,
                    "content": r.content,
                    "start_byte": r.start_byte,
                    "end_byte": r.end_byte,
                    "total_size": r.total_size,
                    "truncated": r.truncated
                }),
                started,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Read a 1-indexed line range `[start_line, end_line]` (inclusive).
    pub async fn read_lines(
        &self,
        path: String,
        start_line: usize,
        end_line: Option<usize>,
    ) -> ProtocolResult<serde_json::Value> {
        let started = Instant::now();
        match self
            .tools
            .read_file_lines(&path, start_line, end_line)
            .await
        {
            Ok(r) => wrap_response(StandardResponse::success(
                "read_lines",
                serde_json::json!({
                    "path": path,
                    "content": r.content,
                    "start_byte": r.start_byte,
                    "end_byte": r.end_byte,
                    "total_size": r.total_size,
                    "truncated": r.truncated
                }),
                started,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// First N lines of a file.
    pub async fn head(&self, path: String, lines: usize) -> ProtocolResult<serde_json::Value> {
        let started = Instant::now();
        match self.tools.read_file_head(&path, lines).await {
            Ok(r) => wrap_response(StandardResponse::success(
                "head",
                serde_json::json!({
                    "path": path,
                    "content": r.content,
                    "lines": lines,
                    "total_size": r.total_size,
                    "truncated": r.truncated
                }),
                started,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    /// Last N lines of a file (efficient — seeks from end).
    pub async fn tail(&self, path: String, lines: usize) -> ProtocolResult<serde_json::Value> {
        let started = Instant::now();
        match self.tools.read_file_tail(&path, lines).await {
            Ok(r) => wrap_response(StandardResponse::success(
                "tail",
                serde_json::json!({
                    "path": path,
                    "content": r.content,
                    "lines": lines,
                    "total_size": r.total_size,
                    "truncated": r.truncated
                }),
                started,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Git read tools (no permission) ====================

    pub async fn git_diff(&self, opts: GitDiffOptions) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.diff(opts).await {
            Ok(out) => wrap_response(StandardResponse::success(
                "git_diff",
                serde_json::to_value(&out)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    pub async fn git_log(
        &self,
        limit: Option<usize>,
        path: Option<String>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.log(limit, path).await {
            Ok(entries) => wrap_response(StandardResponse::success(
                "git_log",
                serde_json::json!({"entries": entries, "count": entries.len()}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    pub async fn git_show(&self, reference: String) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.show(reference).await {
            Ok(out) => wrap_response(StandardResponse::success(
                "git_show",
                serde_json::to_value(&out)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    pub async fn git_branch_list(&self) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.branch_list().await {
            Ok(branches) => wrap_response(StandardResponse::success(
                "git_branch_list",
                serde_json::json!({"branches": branches, "count": branches.len()}),
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    pub async fn git_blame(
        &self,
        path: String,
        line: Option<u32>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.blame(path, line).await {
            Ok(out) => wrap_response(StandardResponse::success(
                "git_blame",
                serde_json::to_value(&out)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    // ==================== Git write tools (policy-gated) ====================

    pub async fn git_add(
        &self,
        ctx: Option<&CallToolContext>,
        paths: Vec<String>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.add(ctx, paths).await {
            Ok(out) => wrap_response(StandardResponse::success(
                "git_add",
                serde_json::to_value(&out)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    pub async fn git_commit(
        &self,
        ctx: Option<&CallToolContext>,
        opts: GitCommitOptions,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.commit(ctx, opts).await {
            Ok(out) => wrap_response(StandardResponse::success(
                "git_commit",
                serde_json::to_value(&out)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    pub async fn git_checkout(
        &self,
        ctx: Option<&CallToolContext>,
        target: String,
        create: bool,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.checkout(ctx, target, create).await {
            Ok(out) => wrap_response(StandardResponse::success(
                "git_checkout",
                serde_json::to_value(&out)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    pub async fn git_reset(
        &self,
        ctx: Option<&CallToolContext>,
        opts: GitResetOptions,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.reset(ctx, opts).await {
            Ok(out) => wrap_response(StandardResponse::success(
                "git_reset",
                serde_json::to_value(&out)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    pub async fn git_branch_create(
        &self,
        ctx: Option<&CallToolContext>,
        name: String,
        start_point: Option<String>,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.branch_create(ctx, name, start_point).await {
            Ok(out) => wrap_response(StandardResponse::success(
                "git_branch_create",
                serde_json::to_value(&out)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    pub async fn git_branch_delete(
        &self,
        ctx: Option<&CallToolContext>,
        name: String,
        force: bool,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.branch_delete(ctx, name, force).await {
            Ok(out) => wrap_response(StandardResponse::success(
                "git_branch_delete",
                serde_json::to_value(&out)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }

    pub async fn git_stash(
        &self,
        ctx: Option<&CallToolContext>,
        opts: GitStashOptions,
    ) -> ProtocolResult<serde_json::Value> {
        let start = Instant::now();
        match self.git.stash(ctx, opts).await {
            Ok(out) => wrap_response(StandardResponse::success(
                "git_stash",
                serde_json::to_value(&out)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?,
                start,
            )),
            Err(e) => Err(protocol_err(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bulk_delete_requires_policy_for_real_delete() {
        let dir = tempfile::tempdir().unwrap();
        let file_tools = FileTools::new(dir.path());
        file_tools
            .write_file("delete.txt", "content")
            .await
            .unwrap();
        let tools = McpTools::new(file_tools);

        let err = tools
            .bulk_delete(
                None,
                "*.txt".to_string(),
                Some(BulkOperationOptions {
                    dry_run: false,
                    ..Default::default()
                }),
            )
            .await
            .unwrap_err();

        assert!(err.to_string().contains("Permission denied"));
        assert!(dir.path().join("delete.txt").exists());
    }

    #[tokio::test]
    async fn bulk_delete_dry_run_skips_policy() {
        let dir = tempfile::tempdir().unwrap();
        let file_tools = FileTools::new(dir.path());
        file_tools
            .write_file("delete.txt", "content")
            .await
            .unwrap();
        let tools = McpTools::new(file_tools);

        tools
            .bulk_delete(
                None,
                "*.txt".to_string(),
                Some(BulkOperationOptions {
                    dry_run: true,
                    ..Default::default()
                }),
            )
            .await
            .unwrap();

        assert!(dir.path().join("delete.txt").exists());
    }

    #[tokio::test]
    async fn health_reports_degraded_in_memory_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_directory = dir.path().join("file");
        std::fs::write(&not_a_directory, "content").unwrap();
        let tools = McpTools::new(FileTools::new(&not_a_directory));

        let response = tools.health_check().await.unwrap();

        assert_eq!(response["data"]["status"], "degraded");
        assert_eq!(response["data"]["snapshot_store"]["type"], "in_memory");
        assert!(
            !response["data"]["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|capability| capability == "persistent_snapshots")
        );
    }

    #[tokio::test]
    async fn write_file_dry_run_previews_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let tools = McpTools::new(FileTools::new(dir.path()));
        tools
            .write_file("a.txt".into(), "old\n".into(), false)
            .await
            .unwrap();

        let response = tools
            .write_file("a.txt".into(), "new\n".into(), true)
            .await
            .unwrap();

        assert_eq!(response["data"]["dry_run"], true);
        let diff = response["data"]["diff_preview"].as_str().unwrap();
        assert!(diff.contains("-old"));
        assert!(diff.contains("+new"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "old\n"
        );
    }

    #[tokio::test]
    async fn write_file_overwrite_snapshots_previous_content() {
        let dir = tempfile::tempdir().unwrap();
        let tools = McpTools::new(FileTools::new(dir.path()));
        tools
            .write_file("a.txt".into(), "old\n".into(), false)
            .await
            .unwrap();

        let response = tools
            .write_file("a.txt".into(), "new\n".into(), false)
            .await
            .unwrap();

        assert_eq!(response["data"]["overwritten_existing"], true);
        let snapshot_hash = response["data"]["snapshot_hash"].as_str().unwrap();
        assert!(
            response["data"]["rollback_hint"]
                .as_str()
                .unwrap()
                .contains(snapshot_hash)
        );

        tools
            .file_tools()
            .rollback("a.txt", snapshot_hash)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "old\n"
        );
    }

    #[tokio::test]
    async fn insert_lines_previews_and_applies() {
        let dir = tempfile::tempdir().unwrap();
        let tools = McpTools::new(FileTools::new(dir.path()));
        tools
            .write_file("a.txt".into(), "one\nthree\n".into(), false)
            .await
            .unwrap();

        let preview = tools
            .insert_lines("a.txt".into(), 2, "two".into(), None, true)
            .await
            .unwrap();
        assert_eq!(preview["data"]["dry_run"], true);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "one\nthree\n"
        );

        tools
            .insert_lines("a.txt".into(), 2, "two".into(), None, false)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "one\ntwo\nthree\n"
        );
    }
}
