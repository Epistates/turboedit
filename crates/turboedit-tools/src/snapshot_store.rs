//! Persistent snapshot storage backed by SQLite (WAL mode).
//!
//! Two flavors of snapshots are managed in a single DB:
//!
//! - **File snapshots** — `(file_path, content_hash) → content` for rollback.
//! - **Workspace snapshots** — labeled bundles of `(file_path, content_hash)`
//!   tuples, used as save points before risky multi-file refactors.
//!
//! The store is wrapped in `Arc<Mutex<Connection>>` so it can be cheaply
//! cloned into `tokio::task::spawn_blocking` calls (SQLite I/O is sync).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use tracing::debug;

use turboedit_core::{Error, Result, SnapshotInfo, compute_hash};

/// Persistent snapshot storage using SQLite with WAL mode.
///
/// Cheaply cloneable — the inner `Connection` is shared via `Arc<Mutex<…>>`.
#[derive(Clone)]
pub struct SnapshotStore {
    conn: Arc<std::sync::Mutex<Connection>>,
    // Dropped after the connection, including clones used by blocking tasks.
    lease: Option<Arc<std::fs::File>>,
}

impl SnapshotStore {
    pub(crate) fn with_lease(mut self, lease: std::fs::File) -> Self {
        self.lease = Some(Arc::new(lease));
        self
    }

    /// Create or open a snapshot database.
    pub fn new(db_path: &Path, wal_mode: bool) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            // Create with owner-only access before SQLite writes any snapshot
            // content, then tighten pre-existing databases before opening them.
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(db_path)
                .map_err(Error::io)?;
            std::fs::set_permissions(db_path, std::fs::Permissions::from_mode(0o600))
                .map_err(Error::io)?;
        }

        let conn = Connection::open(db_path).map_err(|e| {
            Error::Other(format!(
                "Failed to open snapshot database at {:?}: {}",
                db_path, e
            ))
        })?;

        conn.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;")
            .map_err(|e| Error::Other(format!("Failed to configure SQLite pragmas: {}", e)))?;

        if wal_mode {
            conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
                .map_err(|e| Error::Other(format!("Failed to enable WAL mode: {}", e)))?;
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(db_path, std::fs::Permissions::from_mode(0o600))
                .map_err(Error::io)?;
        }

        Self::create_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(std::sync::Mutex::new(conn)),
            lease: None,
        })
    }

    /// Create an in-memory snapshot store (for tests).
    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| Error::Other(format!("Failed to create in-memory database: {}", e)))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(|e| Error::Other(format!("Failed to enable foreign keys: {}", e)))?;
        Self::create_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(std::sync::Mutex::new(conn)),
            lease: None,
        })
    }

    fn create_schema(conn: &Connection) -> Result<()> {
        conn.execute(
            "CREATE TABLE IF NOT EXISTS snapshots (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_path TEXT NOT NULL,
                hash TEXT NOT NULL,
                content TEXT NOT NULL,
                message TEXT,
                timestamp INTEGER NOT NULL,
                UNIQUE(file_path, hash)
            )",
            [],
        )
        .map_err(|e| Error::Other(format!("Failed to create snapshots table: {}", e)))?;

        // Mutation responses expose content hashes. Keep an index of those
        // versions separate from explicit snapshots so list_snapshots keeps
        // its user-facing "named save point" semantics.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS content_versions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_path TEXT NOT NULL,
                hash TEXT NOT NULL,
                content TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                UNIQUE(file_path, hash)
            )",
            [],
        )
        .map_err(|e| Error::Other(format!("Failed to create content_versions table: {}", e)))?;

        conn.execute(
            "CREATE TABLE IF NOT EXISTS workspace_snapshots (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                workspace_hash TEXT NOT NULL UNIQUE,
                message TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                file_count INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| Error::Other(format!("Failed to create workspace_snapshots table: {}", e)))?;

        conn.execute(
            "CREATE TABLE IF NOT EXISTS workspace_snapshot_files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                workspace_hash TEXT NOT NULL,
                file_path TEXT NOT NULL,
                file_hash TEXT NOT NULL,
                FOREIGN KEY(workspace_hash) REFERENCES workspace_snapshots(workspace_hash)
            )",
            [],
        )
        .map_err(|e| {
            Error::Other(format!(
                "Failed to create workspace_snapshot_files table: {}",
                e
            ))
        })?;

        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_snapshots_file_path ON snapshots(file_path)",
            [],
        );
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_snapshots_hash ON snapshots(hash)",
            [],
        );
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_content_versions_file_path ON content_versions(file_path)",
            [],
        );
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_workspace_files_hash ON workspace_snapshot_files(workspace_hash)",
            [],
        );
        Ok(())
    }

    fn now_secs() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_else(|_| {
                tracing::warn!("System clock before Unix epoch, using timestamp 0");
                std::time::Duration::ZERO
            })
            .as_secs() as i64
    }

    // ==================== File snapshots ====================

    pub fn save_snapshot(
        &self,
        file_path: &str,
        content: &str,
        message: Option<&str>,
    ) -> Result<String> {
        let hash = compute_hash(content);
        let timestamp = Self::now_secs();

        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        conn.execute(
            "INSERT INTO snapshots (file_path, hash, content, message, timestamp)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(file_path, hash) DO UPDATE SET
                 content = excluded.content,
                 message = excluded.message,
                 timestamp = excluded.timestamp",
            params![file_path, hash, content, message, timestamp],
        )
        .map_err(|e| Error::Other(format!("Failed to save snapshot: {}", e)))?;

        Ok(hash)
    }

    pub fn get_snapshot(&self, file_path: &str, hash: &str) -> Result<String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let content = conn
            .query_row(
                "SELECT content FROM snapshots WHERE file_path = ?1 AND hash = ?2",
                params![file_path, hash],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| Error::Other(format!("Failed to read snapshot: {}", e)))?
            .ok_or_else(|| Error::SnapshotNotFound(hash.to_string()))?;
        Ok(content)
    }

    pub fn save_content_version(&self, file_path: &str, hash: &str, content: &str) -> Result<()> {
        let timestamp = Self::now_secs();
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        conn.execute(
            "INSERT INTO content_versions (file_path, hash, content, timestamp)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(file_path, hash) DO UPDATE SET
                 content = excluded.content,
                 timestamp = excluded.timestamp",
            params![file_path, hash, content, timestamp],
        )
        .map_err(|e| Error::Other(format!("Failed to save content version: {}", e)))?;
        Ok(())
    }

    pub fn get_content_version(&self, file_path: &str, hash: &str) -> Result<String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        conn.query_row(
            "SELECT content FROM content_versions WHERE file_path = ?1 AND hash = ?2",
            params![file_path, hash],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| Error::Other(format!("Failed to read content version: {}", e)))?
        .ok_or_else(|| Error::SnapshotNotFound(hash.to_string()))
    }

    pub fn clear_content_versions(&self, file_path: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        conn.execute(
            "DELETE FROM content_versions WHERE file_path = ?1",
            params![file_path],
        )
        .map_err(|e| Error::Other(format!("Failed to clear content versions: {}", e)))?;
        Ok(())
    }

    pub fn list_snapshots(&self, file_path: &str) -> Result<Vec<SnapshotInfo>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let mut stmt = conn
            .prepare("SELECT hash, message, timestamp FROM snapshots WHERE file_path = ?1 ORDER BY timestamp DESC, id DESC")
            .map_err(|e| Error::Other(format!("Failed to prepare statement: {}", e)))?;

        let snapshots = stmt
            .query_map(params![file_path], |row| {
                let hash: String = row.get(0)?;
                let message: Option<String> = row.get(1)?;
                let timestamp_secs: i64 = row.get(2)?;
                let timestamp = std::time::UNIX_EPOCH
                    + std::time::Duration::from_secs(u64::try_from(timestamp_secs).unwrap_or(0));
                Ok(SnapshotInfo {
                    hash,
                    message,
                    timestamp,
                })
            })
            .map_err(|e| Error::Other(format!("Failed to query snapshots: {}", e)))?;

        snapshots
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| Error::Other(format!("Failed to collect snapshots: {}", e)))
    }

    pub fn clear_snapshots(&self, file_path: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        conn.execute(
            "DELETE FROM snapshots WHERE file_path = ?1
             AND NOT EXISTS (SELECT 1 FROM workspace_snapshot_files w
                WHERE w.file_path = snapshots.file_path AND w.file_hash = snapshots.hash)",
            params![file_path],
        )
        .map_err(|e| Error::Other(format!("Failed to clear snapshots: {}", e)))?;
        Ok(())
    }

    // ==================== Workspace snapshots ====================

    pub fn save_workspace_snapshot(
        &self,
        workspace_hash: &str,
        message: &str,
        file_hashes: &[(String, String)], // (file_path, file_hash)
    ) -> Result<()> {
        let timestamp = Self::now_secs();

        let mut conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let transaction = conn
            .transaction()
            .map_err(|e| Error::Other(format!("Failed to begin workspace snapshot: {}", e)))?;

        transaction
            .execute(
                "INSERT INTO workspace_snapshots (workspace_hash, message, timestamp, file_count)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(workspace_hash) DO UPDATE SET
                    message = excluded.message,
                    timestamp = excluded.timestamp,
                    file_count = excluded.file_count",
                params![workspace_hash, message, timestamp, file_hashes.len() as i64],
            )
            .map_err(|e| Error::Other(format!("Failed to save workspace snapshot: {}", e)))?;

        transaction
            .execute(
                "DELETE FROM workspace_snapshot_files WHERE workspace_hash = ?1",
                params![workspace_hash],
            )
            .map_err(|e| Error::Other(format!("Failed to replace workspace files: {}", e)))?;

        for (file_path, file_hash) in file_hashes {
            transaction
                .execute(
                    "INSERT INTO workspace_snapshot_files (workspace_hash, file_path, file_hash) VALUES (?1, ?2, ?3)",
                    params![workspace_hash, file_path, file_hash],
                )
                .map_err(|e| Error::Other(format!("Failed to save workspace file: {}", e)))?;
        }

        transaction
            .commit()
            .map_err(|e| Error::Other(format!("Failed to commit workspace snapshot: {}", e)))?;
        Ok(())
    }

    pub fn get_workspace_snapshot_files(
        &self,
        workspace_hash: &str,
    ) -> Result<Vec<(String, String)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let exists = conn
            .query_row(
                "SELECT 1 FROM workspace_snapshots WHERE workspace_hash = ?1",
                params![workspace_hash],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(|e| Error::Other(format!("Failed to read workspace snapshot: {}", e)))?;
        if exists.is_none() {
            return Err(Error::SnapshotNotFound(workspace_hash.to_string()));
        }

        let mut stmt = conn
            .prepare(
                "SELECT file_path, file_hash FROM workspace_snapshot_files WHERE workspace_hash = ?1",
            )
            .map_err(|e| Error::Other(format!("Failed to prepare statement: {}", e)))?;

        let files = stmt
            .query_map(params![workspace_hash], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| Error::Other(format!("Failed to query workspace files: {}", e)))?;

        files
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| Error::Other(format!("Failed to collect workspace files: {}", e)))
    }

    pub fn list_workspace_snapshots(&self) -> Result<Vec<WorkspaceSnapshotMeta>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let mut stmt = conn
            .prepare("SELECT workspace_hash, message, timestamp, file_count FROM workspace_snapshots ORDER BY timestamp DESC, id DESC")
            .map_err(|e| Error::Other(format!("Failed to prepare statement: {}", e)))?;

        let snapshots = stmt
            .query_map([], |row| {
                Ok(WorkspaceSnapshotMeta {
                    hash: row.get(0)?,
                    message: row.get(1)?,
                    timestamp: row.get(2)?,
                    file_count: row.get(3)?,
                })
            })
            .map_err(|e| Error::Other(format!("Failed to query workspace snapshots: {}", e)))?;

        snapshots
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| Error::Other(format!("Failed to collect workspace snapshots: {}", e)))
    }

    // ==================== Async wrappers ====================
    // These offload SQLite I/O to the blocking thread pool so they don't
    // stall the async runtime.

    pub async fn save_snapshot_async(
        &self,
        file_path: String,
        content: String,
        message: Option<String>,
    ) -> Result<String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.save_snapshot(&file_path, &content, message.as_deref())
        })
        .await
        .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    pub async fn get_snapshot_async(&self, file_path: String, hash: String) -> Result<String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.get_snapshot(&file_path, &hash))
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    pub async fn save_content_version_async(
        &self,
        file_path: String,
        hash: String,
        content: String,
    ) -> Result<()> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.save_content_version(&file_path, &hash, &content))
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    pub async fn get_content_version_async(
        &self,
        file_path: String,
        hash: String,
    ) -> Result<String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.get_content_version(&file_path, &hash))
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    pub async fn clear_content_versions_async(&self, file_path: String) -> Result<()> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.clear_content_versions(&file_path))
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    pub async fn list_snapshots_async(&self, file_path: String) -> Result<Vec<SnapshotInfo>> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.list_snapshots(&file_path))
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    pub async fn clear_snapshots_async(&self, file_path: String) -> Result<()> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.clear_snapshots(&file_path))
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    pub async fn save_workspace_snapshot_async(
        &self,
        workspace_hash: String,
        message: String,
        file_hashes: Vec<(String, String)>,
    ) -> Result<()> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.save_workspace_snapshot(&workspace_hash, &message, &file_hashes)
        })
        .await
        .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    pub async fn get_workspace_snapshot_files_async(
        &self,
        workspace_hash: String,
    ) -> Result<Vec<(String, String)>> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.get_workspace_snapshot_files(&workspace_hash))
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    pub async fn list_workspace_snapshots_async(&self) -> Result<Vec<WorkspaceSnapshotMeta>> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.list_workspace_snapshots())
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    // ==================== Expiration policy ====================

    pub fn purge_by_age(&self, max_age_secs: u64) -> Result<usize> {
        if max_age_secs == 0 {
            return Ok(0);
        }
        let cutoff =
            Self::now_secs().saturating_sub(i64::try_from(max_age_secs).unwrap_or(i64::MAX));

        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let deleted = conn
            .execute(
                "DELETE FROM snapshots
                 WHERE timestamp < ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM workspace_snapshot_files AS workspace
                       WHERE workspace.file_path = snapshots.file_path
                         AND workspace.file_hash = snapshots.hash
                   )",
                params![cutoff],
            )
            .map_err(|e| Error::Other(format!("Failed to purge old snapshots: {}", e)))?;

        debug!(
            "Purged {} snapshots older than {} seconds",
            deleted, max_age_secs
        );
        Ok(deleted)
    }

    pub fn purge_per_file_limit(&self, max_per_file: usize) -> Result<usize> {
        if max_per_file == 0 {
            return Ok(0);
        }

        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;

        let total_deleted = conn
            .execute(
                "DELETE FROM snapshots
                 WHERE id IN (
                     SELECT id FROM (
                         SELECT id, ROW_NUMBER() OVER (
                             PARTITION BY file_path ORDER BY timestamp DESC, id DESC
                         ) AS rank FROM snapshots
                     ) WHERE rank > ?1
                 )
                 AND NOT EXISTS (
                     SELECT 1 FROM workspace_snapshot_files AS workspace
                     WHERE workspace.file_path = snapshots.file_path
                       AND workspace.file_hash = snapshots.hash
                 )",
                params![i64::try_from(max_per_file).unwrap_or(i64::MAX)],
            )
            .map_err(|e| Error::Other(format!("Failed to purge excess snapshots: {}", e)))?;

        debug!(
            "Purged {} excess snapshots (limit: {} per file)",
            total_deleted, max_per_file
        );
        Ok(total_deleted)
    }

    pub fn purge_total_limit(&self, max_total: usize) -> Result<usize> {
        if max_total == 0 {
            return Ok(0);
        }

        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;

        let deleted = conn
            .execute(
                "DELETE FROM snapshots
                 WHERE id NOT IN (
                     SELECT id FROM snapshots ORDER BY timestamp DESC, id DESC LIMIT ?1
                 )
                 AND NOT EXISTS (
                     SELECT 1 FROM workspace_snapshot_files AS workspace
                     WHERE workspace.file_path = snapshots.file_path
                       AND workspace.file_hash = snapshots.hash
                 )",
                params![max_total as i64],
            )
            .map_err(|e| Error::Other(format!("Failed to purge excess total snapshots: {}", e)))?;

        debug!(
            "Purged {} excess total snapshots (limit: {})",
            deleted, max_total
        );
        Ok(deleted)
    }

    pub fn run_expiration_policy(
        &self,
        max_age_secs: u64,
        max_per_file: usize,
        max_total: usize,
    ) -> Result<usize> {
        let mut total = 0;
        total += self.purge_by_age(max_age_secs)?;
        total += self.purge_per_file_limit(max_per_file)?;
        total += self.purge_total_limit(max_total)?;

        // Mutation versions are independent of named save points. Apply the
        // same retention limits without evicting explicit snapshots.
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {e}")))?;
        let purge = |sql: &str, param: i64| {
            conn.execute(sql, [param])
                .map_err(|e| Error::Other(format!("Failed to expire mutation versions: {e}")))
        };
        if max_age_secs > 0 {
            let cutoff =
                Self::now_secs().saturating_sub(i64::try_from(max_age_secs).unwrap_or(i64::MAX));
            total += purge("DELETE FROM content_versions WHERE timestamp < ?1", cutoff)?;
        }
        if max_per_file > 0 {
            total += purge(
                "DELETE FROM content_versions WHERE id IN (
                SELECT id FROM (SELECT id, ROW_NUMBER() OVER (
                    PARTITION BY file_path ORDER BY timestamp DESC, id DESC
                ) AS rank FROM content_versions) WHERE rank > ?1
            )",
                i64::try_from(max_per_file).unwrap_or(i64::MAX),
            )?;
        }
        if max_total > 0 {
            total += purge(
                "DELETE FROM content_versions WHERE id IN (
                SELECT id FROM content_versions ORDER BY timestamp DESC, id DESC LIMIT -1 OFFSET ?1
            )",
                i64::try_from(max_total).unwrap_or(i64::MAX),
            )?;
        }
        Ok(total)
    }

    pub async fn run_expiration_policy_async(
        &self,
        max_age_secs: u64,
        max_per_file: usize,
        max_total: usize,
    ) -> Result<usize> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            this.run_expiration_policy(max_age_secs, max_per_file, max_total)
        })
        .await
        .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    pub fn snapshot_count(&self) -> Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM snapshots", [], |row| row.get(0))
            .map_err(|e| Error::Other(format!("Failed to count snapshots: {}", e)))?;
        Ok(count as usize)
    }

    pub fn storage_size(&self) -> Result<u64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let size: i64 = conn
            .query_row(
                "SELECT (SELECT COALESCE(SUM(LENGTH(CAST(content AS BLOB))), 0) FROM snapshots)
                    + (SELECT COALESCE(SUM(LENGTH(CAST(content AS BLOB))), 0) FROM content_versions)",
                [],
                |row| row.get(0),
            )
            .map_err(|e| Error::Other(format!("Failed to calculate storage size: {}", e)))?;
        Ok(size as u64)
    }
}

/// Metadata for a workspace snapshot row.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceSnapshotMeta {
    pub hash: String,
    pub message: String,
    pub timestamp: i64,
    pub file_count: i64,
}

/// Snapshot storage statistics.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct SnapshotStats {
    pub total_count: usize,
    pub storage_size_bytes: u64,
    pub max_age_secs: u64,
    pub max_per_file: usize,
    pub max_total: usize,
}

/// Result of snapshot store initialization.
#[derive(Debug, Clone)]
pub enum SnapshotStoreStatus {
    Persistent(PathBuf),
    InMemory(String),
    Disabled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_snapshot_is_atomic_on_failure() {
        let store = SnapshotStore::in_memory().unwrap();
        {
            let conn = store.conn.lock().unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_bad_workspace_file
                 BEFORE INSERT ON workspace_snapshot_files
                 WHEN NEW.file_path = 'bad'
                 BEGIN
                     SELECT RAISE(ABORT, 'bad file');
                 END;",
            )
            .unwrap();
        }

        let result = store.save_workspace_snapshot(
            "workspace-hash",
            "test",
            &[
                ("good".into(), "hash-a".into()),
                ("bad".into(), "hash-b".into()),
            ],
        );
        assert!(result.is_err());
        assert!(store.list_workspace_snapshots().unwrap().is_empty());
        assert!(matches!(
            store.get_workspace_snapshot_files("workspace-hash"),
            Err(Error::SnapshotNotFound(_))
        ));
    }

    #[test]
    fn get_snapshot_preserves_database_errors() {
        let store = SnapshotStore::in_memory().unwrap();
        {
            let conn = store.conn.lock().unwrap();
            conn.execute("DROP TABLE snapshots", []).unwrap();
        }

        match store.get_snapshot("file.txt", "missing") {
            Err(Error::Other(message)) => assert!(message.contains("Failed to read snapshot")),
            other => panic!("expected database error, got {other:?}"),
        }
    }

    #[test]
    fn missing_workspace_snapshot_is_an_error() {
        let store = SnapshotStore::in_memory().unwrap();
        match store.get_workspace_snapshot_files("missing") {
            Err(Error::SnapshotNotFound(hash)) => assert_eq!(hash, "missing"),
            other => panic!("expected missing workspace snapshot error, got {other:?}"),
        }
    }

    #[test]
    fn versions_expire_independently_and_workspace_references_survive_clear() {
        let store = SnapshotStore::in_memory().unwrap();
        let hash = store.save_snapshot("a", "pinned", None).unwrap();
        store
            .save_workspace_snapshot("w", "save", &[("a".into(), hash.clone())])
            .unwrap();
        store.clear_snapshots("a").unwrap();
        for (path, version) in [("a", "1"), ("a", "2"), ("b", "3")] {
            store.save_content_version(path, version, version).unwrap();
        }
        assert_eq!(store.run_expiration_policy(0, 1, 0).unwrap(), 1);
        assert!(store.get_content_version("a", "1").is_err());
        assert_eq!(store.run_expiration_policy(0, 0, 1).unwrap(), 1);
        assert_eq!(store.get_content_version("b", "3").unwrap(), "3");
        assert_eq!(store.storage_size().unwrap(), 7);
        store
            .conn
            .lock()
            .unwrap()
            .execute("UPDATE content_versions SET timestamp = 0", [])
            .unwrap();
        assert_eq!(store.run_expiration_policy(1, 0, 0).unwrap(), 1);
        assert_eq!(store.get_snapshot("a", &hash).unwrap(), "pinned");
    }

    #[test]
    fn purge_per_file_limit_preserves_workspace_references_across_files() {
        let store = SnapshotStore::in_memory().unwrap();
        let h_a1 = store.save_snapshot("a.txt", "a1", Some("first")).unwrap();
        let h_a2 = store.save_snapshot("a.txt", "a2", Some("second")).unwrap();
        let h_a3 = store.save_snapshot("a.txt", "a3", Some("third")).unwrap();

        let h_b1 = store.save_snapshot("b.txt", "b1", Some("first")).unwrap();
        let h_b2 = store.save_snapshot("b.txt", "b2", Some("second")).unwrap();
        let h_b3 = store.save_snapshot("b.txt", "b3", Some("third")).unwrap();

        // Pin oldest snapshot of a.txt in a workspace snapshot.
        store
            .save_workspace_snapshot("ws-1", "pin a1", &[("a.txt".into(), h_a1.clone())])
            .unwrap();

        // Keep newest 1 per file:
        // - a.txt: keeps a3 (rank 1) and a1 (workspace-pinned); purges a2 (rank 2).
        // - b.txt: keeps b3 (rank 1); purges b1 and b2.
        let deleted = store.purge_per_file_limit(1).unwrap();
        assert_eq!(deleted, 3);

        assert_eq!(store.get_snapshot("a.txt", &h_a1).unwrap(), "a1");
        assert!(matches!(
            store.get_snapshot("a.txt", &h_a2),
            Err(Error::SnapshotNotFound(_))
        ));
        assert_eq!(store.get_snapshot("a.txt", &h_a3).unwrap(), "a3");

        assert!(matches!(
            store.get_snapshot("b.txt", &h_b1),
            Err(Error::SnapshotNotFound(_))
        ));
        assert!(matches!(
            store.get_snapshot("b.txt", &h_b2),
            Err(Error::SnapshotNotFound(_))
        ));
        assert_eq!(store.get_snapshot("b.txt", &h_b3).unwrap(), "b3");
    }

    #[test]
    fn on_conflict_updates_in_place_and_negative_timestamp_clamps() {
        let store = SnapshotStore::in_memory().unwrap();
        let hash = store.save_snapshot("f.txt", "same", Some("m1")).unwrap();
        let first_id: i64 = store
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT id FROM snapshots WHERE file_path = 'f.txt' AND hash = ?1",
                [&hash],
                |r| r.get(0),
            )
            .unwrap();

        store.save_snapshot("f.txt", "same", Some("m2")).unwrap();
        let (second_id, message): (i64, String) = store
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT id, message FROM snapshots WHERE file_path = 'f.txt' AND hash = ?1",
                [&hash],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(first_id, second_id);
        assert_eq!(message, "m2");

        // Negative timestamp should clamp to UNIX_EPOCH instead of wrapping to year 2554.
        store
            .conn
            .lock()
            .unwrap()
            .execute("UPDATE snapshots SET timestamp = -42", [])
            .unwrap();
        let list = store.list_snapshots("f.txt").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].timestamp, std::time::UNIX_EPOCH);
    }

    #[test]
    fn foreign_keys_and_busy_timeout_are_enabled() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let db_path = temp_dir.path().join("snapshots.db");
        let store1 = SnapshotStore::new(&db_path, true).unwrap();
        let store2 = SnapshotStore::new(&db_path, true).unwrap();

        {
            let conn = store1.conn.lock().unwrap();
            let timeout: i64 = conn
                .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
                .unwrap();
            assert_eq!(timeout, 5000);
            let fk: i64 = conn
                .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
                .unwrap();
            assert_eq!(fk, 1);
            // Violating FK must fail.
            let fk_err = conn.execute(
                "INSERT INTO workspace_snapshot_files (workspace_hash, file_path, file_hash)
                 VALUES ('missing-ws', 'a.txt', 'h1')",
                [],
            );
            assert!(fk_err.is_err());
        }

        // Concurrent multi-connection writes should succeed via WAL + busy_timeout.
        let s1 = store1.clone();
        let s2 = store2.clone();
        let t1 = std::thread::spawn(move || {
            for i in 0..25 {
                s1.save_snapshot("shared.txt", &format!("v1-{i}"), None)
                    .unwrap();
            }
        });
        let t2 = std::thread::spawn(move || {
            for i in 0..25 {
                s2.save_snapshot("shared.txt", &format!("v2-{i}"), None)
                    .unwrap();
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();
        assert_eq!(store1.snapshot_count().unwrap(), 50);
    }
}
