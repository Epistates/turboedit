//! File operation tools with persistent snapshot storage
//!
//! Uses:
//! - SQLite for persistent snapshot storage (WAL mode for concurrency)
//! - gix for proper git integration
//! - diffy for unified diff parsing and patching
//! - SIMD-accelerated search via stringzilla
//! - Rate limiting via governor
//! - Request ID tracking for idempotency

use crate::metrics::get_metrics;
use dashmap::DashMap;
use governor::{
    Quota, RateLimiter,
    clock::DefaultClock,
    state::{InMemoryState, NotKeyed},
};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tokio::io::AsyncWriteExt;
use tracing::{debug, info, instrument, warn};
use turboedit_core::{
    EditEngine, EditResult, Error, HistoryManager, Result, SnapshotInfo, compute_hash,
};
use ulid::Ulid;

// File system utilities
use globset::Glob;
use ignore::WalkBuilder;
use walkdir::WalkDir;

// SQLite for persistent storage
use rusqlite::{Connection, params};

/// Configuration for FileTools
#[derive(Debug, Clone)]
pub struct FileToolsConfig {
    /// Maximum file size in bytes for single-read operations (default: 50MB)
    pub max_file_size: u64,
    /// Maximum number of files for batch operations (default: 1000)
    pub max_batch_files: usize,
    /// Maximum depth for directory traversal (default: 20)
    pub max_depth: usize,
    /// Rate limit: requests per second (default: 100)
    pub rate_limit_per_second: u32,
    /// Enable SQLite WAL mode (default: true)
    pub sqlite_wal_mode: bool,
    /// Request timeout in seconds (default: 300)
    pub request_timeout_secs: u64,
    /// Enable metrics collection (default: true)
    pub enable_metrics: bool,
    /// Snapshot expiration: max age in seconds (default: 7 days, 0 = no expiration)
    pub snapshot_max_age_secs: u64,
    /// Snapshot expiration: max snapshots per file (default: 100, 0 = unlimited)
    pub snapshot_max_per_file: usize,
    /// Snapshot expiration: max total snapshots (default: 10000, 0 = unlimited)
    pub snapshot_max_total: usize,
    /// Edit operation timeout in milliseconds (default: 30000, protects against DoS via fuzzy matching)
    pub edit_timeout_ms: u64,
}

impl Default for FileToolsConfig {
    fn default() -> Self {
        Self {
            max_file_size: 50 * 1024 * 1024, // 50MB
            max_batch_files: 1000,
            max_depth: 20,
            rate_limit_per_second: 100,
            sqlite_wal_mode: true,
            request_timeout_secs: 300,
            enable_metrics: true,
            snapshot_max_age_secs: 7 * 24 * 60 * 60, // 7 days
            snapshot_max_per_file: 100,
            snapshot_max_total: 10000,
            edit_timeout_ms: 30_000, // 30 seconds
        }
    }
}

/// Persistent snapshot storage using SQLite with WAL mode
///
/// Uses Arc<Mutex<Connection>> internally to allow cloning for spawn_blocking operations.
#[derive(Clone)]
pub struct SnapshotStore {
    conn: Arc<std::sync::Mutex<Connection>>,
}

impl SnapshotStore {
    /// Create or open a snapshot database with WAL mode
    pub fn new(db_path: &Path, wal_mode: bool) -> Result<Self> {
        let conn = Connection::open(db_path).map_err(|e| {
            Error::Other(format!(
                "Failed to open snapshot database at {:?}: {}",
                db_path, e
            ))
        })?;

        // Enable WAL mode for better concurrent read performance
        if wal_mode {
            conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
                .map_err(|e| Error::Other(format!("Failed to enable WAL mode: {}", e)))?;
        }

        // Create tables if they don't exist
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

        // Create indexes for faster lookups
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_snapshots_file_path ON snapshots(file_path)",
            [],
        )
        .ok();
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_snapshots_hash ON snapshots(hash)",
            [],
        )
        .ok();
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_workspace_files_hash ON workspace_snapshot_files(workspace_hash)",
            [],
        )
        .ok();

        Ok(Self {
            conn: Arc::new(std::sync::Mutex::new(conn)),
        })
    }

    /// Create an in-memory snapshot store (for testing)
    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| Error::Other(format!("Failed to create in-memory database: {}", e)))?;

        // Create tables
        conn.execute(
            "CREATE TABLE snapshots (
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

        conn.execute(
            "CREATE TABLE workspace_snapshots (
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
            "CREATE TABLE workspace_snapshot_files (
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

        Ok(Self {
            conn: Arc::new(std::sync::Mutex::new(conn)),
        })
    }

    /// Save a snapshot
    pub fn save_snapshot(
        &self,
        file_path: &str,
        content: &str,
        message: Option<&str>,
    ) -> Result<String> {
        let hash = compute_hash(content);
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_else(|_| {
                tracing::warn!("System clock before Unix epoch, using timestamp 0");
                std::time::Duration::ZERO
            })
            .as_secs() as i64;

        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        conn.execute(
                "INSERT OR REPLACE INTO snapshots (file_path, hash, content, message, timestamp) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![file_path, hash, content, message, timestamp],
            )
            .map_err(|e| Error::Other(format!("Failed to save snapshot: {}", e)))?;

        Ok(hash)
    }

    /// Get a snapshot by hash
    pub fn get_snapshot(&self, file_path: &str, hash: &str) -> Result<String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let content: String = conn
            .query_row(
                "SELECT content FROM snapshots WHERE file_path = ?1 AND hash = ?2",
                params![file_path, hash],
                |row| row.get(0),
            )
            .map_err(|_| Error::SnapshotNotFound(hash.to_string()))?;

        Ok(content)
    }

    /// List snapshots for a file
    pub fn list_snapshots(&self, file_path: &str) -> Result<Vec<SnapshotInfo>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let mut stmt = conn
            .prepare("SELECT hash, message, timestamp FROM snapshots WHERE file_path = ?1 ORDER BY timestamp DESC")
            .map_err(|e| Error::Other(format!("Failed to prepare statement: {}", e)))?;

        let snapshots = stmt
            .query_map(params![file_path], |row| {
                let hash: String = row.get(0)?;
                let message: Option<String> = row.get(1)?;
                let timestamp_secs: i64 = row.get(2)?;
                let timestamp =
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(timestamp_secs as u64);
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

    /// Clear snapshots for a file
    pub fn clear_snapshots(&self, file_path: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        conn.execute(
            "DELETE FROM snapshots WHERE file_path = ?1",
            params![file_path],
        )
        .map_err(|e| Error::Other(format!("Failed to clear snapshots: {}", e)))?;
        Ok(())
    }

    /// Save a workspace snapshot
    pub fn save_workspace_snapshot(
        &self,
        workspace_hash: &str,
        message: &str,
        file_hashes: &[(String, String)], // (file_path, file_hash)
    ) -> Result<()> {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_else(|_| {
                tracing::warn!("System clock before Unix epoch, using timestamp 0");
                std::time::Duration::ZERO
            })
            .as_secs() as i64;

        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        conn.execute(
                "INSERT INTO workspace_snapshots (workspace_hash, message, timestamp, file_count) VALUES (?1, ?2, ?3, ?4)",
                params![workspace_hash, message, timestamp, file_hashes.len() as i64],
            )
            .map_err(|e| Error::Other(format!("Failed to save workspace snapshot: {}", e)))?;

        for (file_path, file_hash) in file_hashes {
            conn.execute(
                    "INSERT INTO workspace_snapshot_files (workspace_hash, file_path, file_hash) VALUES (?1, ?2, ?3)",
                    params![workspace_hash, file_path, file_hash],
                )
                .map_err(|e| Error::Other(format!("Failed to save workspace file: {}", e)))?;
        }

        Ok(())
    }

    /// Get workspace snapshot files
    pub fn get_workspace_snapshot_files(
        &self,
        workspace_hash: &str,
    ) -> Result<Vec<(String, String)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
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

    /// List workspace snapshots
    pub fn list_workspace_snapshots(&self) -> Result<Vec<WorkspaceSnapshotMeta>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let mut stmt = conn
            .prepare("SELECT workspace_hash, message, timestamp, file_count FROM workspace_snapshots ORDER BY timestamp DESC")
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

    // ==================== Async Wrappers ====================
    // These methods use spawn_blocking to avoid blocking the async runtime.

    /// Save a snapshot asynchronously (offloads SQLite I/O to blocking thread pool)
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

    /// Get a snapshot asynchronously (offloads SQLite I/O to blocking thread pool)
    pub async fn get_snapshot_async(&self, file_path: String, hash: String) -> Result<String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.get_snapshot(&file_path, &hash))
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    /// List snapshots asynchronously (offloads SQLite I/O to blocking thread pool)
    pub async fn list_snapshots_async(&self, file_path: String) -> Result<Vec<SnapshotInfo>> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.list_snapshots(&file_path))
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    /// Clear snapshots asynchronously (offloads SQLite I/O to blocking thread pool)
    pub async fn clear_snapshots_async(&self, file_path: String) -> Result<()> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.clear_snapshots(&file_path))
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    /// Save workspace snapshot asynchronously (offloads SQLite I/O to blocking thread pool)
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

    /// Get workspace snapshot files asynchronously (offloads SQLite I/O to blocking thread pool)
    pub async fn get_workspace_snapshot_files_async(
        &self,
        workspace_hash: String,
    ) -> Result<Vec<(String, String)>> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.get_workspace_snapshot_files(&workspace_hash))
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    /// List workspace snapshots asynchronously (offloads SQLite I/O to blocking thread pool)
    pub async fn list_workspace_snapshots_async(&self) -> Result<Vec<WorkspaceSnapshotMeta>> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.list_workspace_snapshots())
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?
    }

    // ==================== Expiration Policy Methods ====================

    /// Purge snapshots older than the given age (in seconds)
    pub fn purge_by_age(&self, max_age_secs: u64) -> Result<usize> {
        if max_age_secs == 0 {
            return Ok(0);
        }
        let cutoff = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_else(|_| {
                tracing::warn!("System clock before Unix epoch, using timestamp 0");
                std::time::Duration::ZERO
            })
            .as_secs() as i64
            - max_age_secs as i64;

        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let deleted = conn
            .execute(
                "DELETE FROM snapshots WHERE timestamp < ?1",
                params![cutoff],
            )
            .map_err(|e| Error::Other(format!("Failed to purge old snapshots: {}", e)))?;

        debug!(
            "Purged {} snapshots older than {} seconds",
            deleted, max_age_secs
        );
        Ok(deleted)
    }

    /// Purge excess snapshots per file, keeping only the most recent N
    pub fn purge_per_file_limit(&self, max_per_file: usize) -> Result<usize> {
        if max_per_file == 0 {
            return Ok(0);
        }

        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;

        // Get all unique file paths
        let mut stmt = conn
            .prepare("SELECT DISTINCT file_path FROM snapshots")
            .map_err(|e| Error::Other(format!("Failed to prepare statement: {}", e)))?;
        let file_paths: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .map_err(|e| Error::Other(format!("Failed to query file paths: {}", e)))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);

        let mut total_deleted = 0;

        for file_path in file_paths {
            // Delete all but the most recent N snapshots for this file
            let deleted = conn
                .execute(
                    "DELETE FROM snapshots WHERE file_path = ?1 AND id NOT IN (
                    SELECT id FROM snapshots WHERE file_path = ?1
                    ORDER BY timestamp DESC LIMIT ?2
                )",
                    params![file_path, max_per_file as i64],
                )
                .map_err(|e| Error::Other(format!("Failed to purge excess snapshots: {}", e)))?;
            total_deleted += deleted;
        }

        debug!(
            "Purged {} excess snapshots (limit: {} per file)",
            total_deleted, max_per_file
        );
        Ok(total_deleted)
    }

    /// Purge excess total snapshots, keeping only the most recent N globally
    pub fn purge_total_limit(&self, max_total: usize) -> Result<usize> {
        if max_total == 0 {
            return Ok(0);
        }

        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;

        // Delete all but the most recent N snapshots globally
        let deleted = conn
            .execute(
                "DELETE FROM snapshots WHERE id NOT IN (
                SELECT id FROM snapshots ORDER BY timestamp DESC LIMIT ?1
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

    /// Run all expiration policies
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
        Ok(total)
    }

    /// Run expiration policy asynchronously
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

    /// Get total snapshot count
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

    /// Get total storage size in bytes (approximate)
    pub fn storage_size(&self) -> Result<u64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| Error::Other(format!("Lock error: {}", e)))?;
        let size: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(content)), 0) FROM snapshots",
                [],
                |row| row.get(0),
            )
            .map_err(|e| Error::Other(format!("Failed to calculate storage size: {}", e)))?;
        Ok(size as u64)
    }
}

/// Metadata for workspace snapshots
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceSnapshotMeta {
    pub hash: String,
    pub message: String,
    pub timestamp: i64,
    pub file_count: i64,
}

/// Snapshot storage statistics
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct SnapshotStats {
    /// Total number of snapshots stored
    pub total_count: usize,
    /// Total storage size in bytes
    pub storage_size_bytes: u64,
    /// Configured max age in seconds (0 = unlimited)
    pub max_age_secs: u64,
    /// Configured max snapshots per file (0 = unlimited)
    pub max_per_file: usize,
    /// Configured max total snapshots (0 = unlimited)
    pub max_total: usize,
}

/// Result of snapshot store initialization
#[derive(Debug, Clone)]
pub enum SnapshotStoreStatus {
    /// Persistent storage is active
    Persistent(PathBuf),
    /// Fell back to in-memory (with reason)
    InMemory(String),
    /// Storage is disabled
    Disabled,
}

/// File operations manager with persistent snapshot storage
#[derive(Clone)]
pub struct FileTools {
    /// Working directory (base path for operations)
    working_dir: PathBuf,
    /// Configuration
    config: FileToolsConfig,
    /// In-memory history managers per file (fallback)
    histories: Arc<RwLock<HashMap<String, HistoryManager>>>,
    /// Persistent snapshot store
    snapshot_store: Arc<RwLock<Option<SnapshotStore>>>,
    /// Snapshot store status (for reporting)
    snapshot_store_status: Arc<RwLock<SnapshotStoreStatus>>,
    /// Edit engine for 3-way merge and patch operations
    edit_engine: EditEngine,
    /// Rate limiter
    rate_limiter: Arc<RateLimiter<NotKeyed, InMemoryState, DefaultClock>>,
    /// Request ID cache for idempotency (request_id -> (result, timestamp))
    request_cache: Arc<DashMap<String, CachedRequest>>,
    /// Counter for snapshot operations (for periodic cleanup)
    snapshot_counter: Arc<std::sync::atomic::AtomicU64>,
    /// Flag to prevent concurrent expiration tasks
    expiration_running: Arc<std::sync::atomic::AtomicBool>,
}

/// Cached request with TTL tracking
#[derive(Clone)]
struct CachedRequest {
    result: serde_json::Value,
    created_at: std::time::Instant,
}

/// Default TTL for cached requests (15 minutes)
const REQUEST_CACHE_TTL_SECS: u64 = 900;

impl FileTools {
    /// Create new file tools with a working directory and default config
    pub fn new(working_dir: impl AsRef<Path>) -> Self {
        Self::with_config(working_dir, FileToolsConfig::default())
    }

    /// Create new file tools with custom configuration
    pub fn with_config(working_dir: impl AsRef<Path>, config: FileToolsConfig) -> Self {
        let canonical_working_dir = working_dir
            .as_ref()
            .canonicalize()
            .unwrap_or_else(|_| working_dir.as_ref().to_path_buf());

        // Try to create persistent snapshot store
        let db_path = canonical_working_dir
            .join(".turboedit")
            .join("snapshots.db");
        let (snapshot_store, status) = match Self::init_snapshot_store(
            &db_path,
            config.sqlite_wal_mode,
        ) {
            Ok(store) => {
                info!("Initialized persistent snapshot store at {:?}", db_path);
                (Some(store), SnapshotStoreStatus::Persistent(db_path))
            }
            Err(e) => {
                warn!(
                    "Failed to initialize persistent snapshot store: {}. Using in-memory fallback.",
                    e
                );
                (None, SnapshotStoreStatus::InMemory(e.to_string()))
            }
        };

        // Create rate limiter
        let quota = Quota::per_second(
            NonZeroU32::new(config.rate_limit_per_second).unwrap_or(NonZeroU32::new(100).unwrap()),
        );
        let rate_limiter = Arc::new(RateLimiter::direct(quota));

        Self {
            working_dir: canonical_working_dir,
            config,
            histories: Arc::new(RwLock::new(HashMap::new())),
            snapshot_store: Arc::new(RwLock::new(snapshot_store)),
            snapshot_store_status: Arc::new(RwLock::new(status)),
            edit_engine: EditEngine::new(),
            rate_limiter,
            request_cache: Arc::new(DashMap::new()),
            snapshot_counter: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            expiration_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Initialize snapshot store with proper error handling
    fn init_snapshot_store(db_path: &Path, wal_mode: bool) -> Result<SnapshotStore> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                Error::Other(format!(
                    "Failed to create snapshot directory {:?}: {}",
                    parent, e
                ))
            })?;
        }
        SnapshotStore::new(db_path, wal_mode)
    }

    /// Create file tools with current directory as working dir
    pub fn with_cwd() -> Result<Self> {
        let cwd = std::env::current_dir().map_err(Error::io)?;
        Ok(Self::new(cwd))
    }

    /// Get the working directory
    pub fn working_dir(&self) -> &Path {
        &self.working_dir
    }

    /// Get working directory as a string for display/serialization
    pub fn working_dir_string(&self) -> String {
        self.working_dir.display().to_string()
    }

    /// Get snapshot store status
    pub fn snapshot_store_status(&self) -> SnapshotStoreStatus {
        self.snapshot_store_status
            .read()
            .map(|s| s.clone())
            .unwrap_or(SnapshotStoreStatus::Disabled)
    }

    /// Get configuration
    pub fn config(&self) -> &FileToolsConfig {
        &self.config
    }

    /// Generate a new request ID
    pub fn generate_request_id() -> String {
        Ulid::new().to_string()
    }

    /// Check rate limit - returns error if rate exceeded
    async fn check_rate_limit(&self) -> Result<()> {
        self.rate_limiter.until_ready().await;
        Ok(())
    }

    /// Check if a request ID has already been processed (for idempotency)
    /// Returns None if expired or not found
    pub fn check_idempotency(&self, request_id: &str) -> Option<serde_json::Value> {
        if let Some(cached) = self.request_cache.get(request_id) {
            // Check TTL
            if cached.created_at.elapsed().as_secs() < REQUEST_CACHE_TTL_SECS {
                return Some(cached.result.clone());
            }
            // Entry is expired, remove it
            drop(cached); // Release the read lock before removing
            self.request_cache.remove(request_id);
        }
        None
    }

    /// Cache a request result for idempotency
    pub fn cache_request(&self, request_id: &str, result: serde_json::Value) {
        // Clean up expired entries periodically (every 100 inserts)
        if self.request_cache.len().is_multiple_of(100) {
            self.cleanup_expired_cache();
        }

        self.request_cache.insert(
            request_id.to_string(),
            CachedRequest {
                result,
                created_at: std::time::Instant::now(),
            },
        );
    }

    /// Remove expired entries from the request cache
    fn cleanup_expired_cache(&self) {
        let now = std::time::Instant::now();
        self.request_cache.retain(|_, cached| {
            now.duration_since(cached.created_at).as_secs() < REQUEST_CACHE_TTL_SECS
        });
    }

    /// Apply configured request timeout to an async operation
    ///
    /// Returns Error::Other with timeout message if the operation exceeds the configured timeout.
    /// Use this to wrap long-running operations that should respect the timeout configuration.
    ///
    /// # Example
    /// ```ignore
    /// let result = self.with_timeout(self.find_and_replace(...)).await?;
    /// ```
    pub async fn with_timeout<T, F>(&self, future: F) -> Result<T>
    where
        F: std::future::Future<Output = Result<T>>,
    {
        let timeout_duration = std::time::Duration::from_secs(self.config.request_timeout_secs);
        match tokio::time::timeout(timeout_duration, future).await {
            Ok(result) => result,
            Err(_elapsed) => Err(Error::Other(format!(
                "Operation timed out after {} seconds",
                self.config.request_timeout_secs
            ))),
        }
    }

    /// Get the configured request timeout in seconds
    pub fn request_timeout_secs(&self) -> u64 {
        self.config.request_timeout_secs
    }

    /// Validate that the working directory exists and is accessible
    pub fn validate_working_dir(&self) -> Result<WorkingDirInfo> {
        let resolved = &self.working_dir;

        if !resolved.exists() {
            return Err(Error::Other(format!(
                "Working directory does not exist: {}",
                resolved.display()
            )));
        }

        if !resolved.is_dir() {
            return Err(Error::Other(format!(
                "Working directory is not a directory: {}",
                resolved.display()
            )));
        }

        let can_read = std::fs::read_dir(resolved).is_ok();

        let can_write = {
            let temp_file = resolved.join(".turboedit_write_test");
            let write_result = std::fs::write(&temp_file, "test");
            if write_result.is_ok() {
                let _ = std::fs::remove_file(&temp_file);
                true
            } else {
                false
            }
        };

        let snapshot_status = match self.snapshot_store_status.read() {
            Ok(status) => match &*status {
                SnapshotStoreStatus::Persistent(path) => {
                    Some(format!("persistent: {}", path.display()))
                }
                SnapshotStoreStatus::InMemory(reason) => Some(format!("in-memory ({})", reason)),
                SnapshotStoreStatus::Disabled => None,
            },
            Err(_) => None,
        };

        Ok(WorkingDirInfo {
            path: resolved.display().to_string(),
            exists: true,
            is_directory: true,
            can_read,
            can_write,
            canonical_path: resolved
                .canonicalize()
                .ok()
                .map(|p| p.display().to_string()),
            snapshot_store_status: snapshot_status,
        })
    }

    /// Resolve a path safely without following symlinks.
    ///
    /// Security considerations:
    /// - Never follows symlinks (prevents symlink attacks)
    /// - Validates that final path is within working_dir
    /// - Uses component-by-component resolution to prevent TOCTOU races
    /// - Handles both absolute and relative paths securely
    /// - Fully normalizes symlink targets to catch traversal via relative symlinks
    fn resolve_path(&self, path: &str) -> Result<PathBuf> {
        use std::path::Component;

        let path_buf = PathBuf::from(path);
        let canonical_working_dir = &self.working_dir;

        // Helper: normalize a path component-by-component, resolving .. without following symlinks
        fn normalize_path(path: &Path) -> PathBuf {
            let mut normalized = PathBuf::new();
            for component in path.components() {
                match component {
                    Component::Prefix(p) => normalized.push(p.as_os_str()),
                    Component::RootDir => normalized.push(Component::RootDir),
                    Component::ParentDir => {
                        normalized.pop();
                    }
                    Component::CurDir => {}
                    Component::Normal(name) => normalized.push(name),
                }
            }
            normalized
        }

        // Helper: check if a path component is a symlink and validate its target
        // Uses read_link() directly to avoid TOCTOU race (no separate is_symlink check)
        fn check_symlink_bounds(path: &Path, working_dir: &Path) -> Result<()> {
            match std::fs::read_link(path) {
                Ok(target) => {
                    // Symlink exists - resolve and validate its target
                    let resolved_target = if target.is_absolute() {
                        normalize_path(&target)
                    } else {
                        // Relative symlink: resolve against parent directory
                        let parent = path.parent().unwrap_or(Path::new("."));
                        normalize_path(&parent.join(&target))
                    };

                    // Check if resolved target escapes working_dir
                    if !resolved_target.starts_with(working_dir) {
                        return Err(Error::path_traversal(path.to_path_buf()));
                    }
                    Ok(())
                }
                Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
                    // Not a symlink - this is fine
                    Ok(())
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Path doesn't exist yet - this is fine (for write operations)
                    Ok(())
                }
                Err(_) => {
                    // Other errors (permission denied, etc.) - path doesn't exist or can't be read
                    // This is okay for new files, we'll catch actual errors during file operations
                    Ok(())
                }
            }
        }

        // Start with the base path
        let base_path = if path_buf.is_absolute() {
            path_buf.clone()
        } else {
            canonical_working_dir.join(&path_buf)
        };

        // Build normalized path component-by-component
        let mut normalized = PathBuf::new();
        for component in base_path.components() {
            match component {
                Component::Prefix(p) => normalized.push(p.as_os_str()),
                Component::RootDir => normalized.push(Component::RootDir),
                Component::ParentDir => {
                    // Check if popping would escape working_dir bounds
                    if normalized.starts_with(canonical_working_dir) {
                        // We're within working_dir - only pop if we're deeper than working_dir
                        if normalized != *canonical_working_dir {
                            normalized.pop();
                        } else {
                            // Attempting to escape working_dir - reject immediately
                            return Err(Error::path_traversal(base_path.clone()));
                        }
                    } else {
                        // Not yet at working_dir - continue building path normally
                        normalized.pop();
                    }
                }
                Component::CurDir => {}
                Component::Normal(name) => {
                    normalized.push(name);
                    // Check for symlinks at each step (atomic: read_link handles race)
                    check_symlink_bounds(&normalized, canonical_working_dir)?;
                }
            }
        }

        // Final bounds check on normalized path
        if !normalized.starts_with(canonical_working_dir) {
            return Err(Error::path_traversal(normalized));
        }

        Ok(normalized)
    }

    /// Check file size against limit
    async fn check_file_size(&self, path: &Path) -> Result<u64> {
        let metadata = tokio::fs::metadata(path).await.map_err(Error::io)?;
        let size = metadata.len();
        if size > self.config.max_file_size {
            return Err(Error::Other(format!(
                "File size {} bytes exceeds maximum allowed {} bytes. Use streaming API for large files.",
                size, self.config.max_file_size
            )));
        }
        Ok(size)
    }

    /// Read file contents with rate limiting and size checks
    #[instrument(skip(self), fields(path = %path))]
    pub async fn read_file(&self, path: &str) -> Result<String> {
        let guard = get_metrics().map(|m| m.operation_start("read_file"));

        self.check_rate_limit().await?;
        let resolved = self.resolve_path(path)?;

        if !resolved.exists() {
            if let Some(g) = guard {
                g.failure("file_not_found");
            }
            return Err(Error::file_not_found(resolved));
        }

        self.check_file_size(&resolved).await?;

        match tokio::fs::read_to_string(&resolved).await {
            Ok(content) => {
                if let Some(metrics) = get_metrics() {
                    metrics.record_file_io("read_file", content.len() as u64, false);
                }
                if let Some(g) = guard {
                    g.success();
                }
                Ok(content)
            }
            Err(e) => {
                if let Some(g) = guard {
                    g.failure("io_error");
                }
                Err(Error::io(e))
            }
        }
    }

    /// Write file contents with proper flush (creates parent directories as needed)
    #[instrument(skip(self, content), fields(path = %path, content_len = content.len()))]
    pub async fn write_file(&self, path: &str, content: &str) -> Result<()> {
        let guard = get_metrics().map(|m| m.operation_start("write_file"));
        let content_len = content.len() as u64;

        self.check_rate_limit().await?;
        let resolved = self.resolve_path(path)?;

        if let Some(parent) = resolved.parent()
            && let Err(e) = tokio::fs::create_dir_all(parent).await
        {
            if let Some(g) = guard {
                g.failure("dir_create_error");
            }
            return Err(Error::io(e));
        }

        // Use proper async file writing with explicit flush
        let write_result = async {
            let mut file = tokio::fs::File::create(&resolved)
                .await
                .map_err(Error::io)?;
            file.write_all(content.as_bytes())
                .await
                .map_err(Error::io)?;
            file.flush().await.map_err(Error::io)?;
            file.sync_all().await.map_err(Error::io)?;
            Ok::<(), Error>(())
        }
        .await;

        match write_result {
            Ok(()) => {
                if let Some(metrics) = get_metrics() {
                    metrics.record_file_io("write_file", content_len, true);
                }
                if let Some(g) = guard {
                    g.success();
                }
                debug!("Successfully wrote {} bytes to {:?}", content_len, resolved);
                Ok(())
            }
            Err(e) => {
                if let Some(g) = guard {
                    g.failure("io_error");
                }
                Err(e)
            }
        }
    }

    /// Edit file using SEARCH/REPLACE blocks with fuzzy matching
    #[instrument(skip(self, edits), fields(path = %path))]
    pub async fn edit_file(
        &self,
        path: &str,
        edits: &str,
        expected_hash: Option<&str>,
        dry_run: bool,
    ) -> Result<EditResult> {
        let guard = get_metrics().map(|m| m.operation_start("edit_file"));

        self.check_rate_limit().await?;
        let resolved = self.resolve_path(path)?;
        let current_content = match tokio::fs::read_to_string(&resolved).await {
            Ok(c) => c,
            Err(e) => {
                if let Some(g) = guard {
                    g.failure("io_error");
                }
                return Err(Error::io(e));
            }
        };

        if let Some(expected) = expected_hash {
            let actual = compute_hash(&current_content);
            if expected != actual {
                if let Some(g) = guard {
                    g.failure("hash_mismatch");
                }
                return Err(Error::hash_mismatch(expected.to_string(), actual));
            }
        }

        let blocks = match self.edit_engine.parse_blocks(edits) {
            Ok(b) => b,
            Err(e) => {
                if let Some(g) = guard {
                    g.failure("parse_error");
                }
                return Err(e);
            }
        };

        // Apply edits with timeout protection against DoS via expensive fuzzy matching
        let edit_timeout = std::time::Duration::from_millis(self.config.edit_timeout_ms);
        let edit_engine = self.edit_engine.clone();
        let content_clone = current_content.clone();
        let blocks_clone = blocks.clone();

        let edit_result = tokio::time::timeout(
            edit_timeout,
            tokio::task::spawn_blocking(move || {
                edit_engine.apply_edits(&content_clone, &blocks_clone, dry_run)
            }),
        )
        .await;

        let result = match edit_result {
            Ok(Ok(Ok(r))) => r,
            Ok(Ok(Err(e))) => {
                if let Some(g) = guard {
                    g.failure("apply_error");
                }
                return Err(e);
            }
            Ok(Err(e)) => {
                if let Some(g) = guard {
                    g.failure("spawn_error");
                }
                return Err(Error::Other(format!("Edit task panicked: {}", e)));
            }
            Err(_) => {
                if let Some(g) = guard {
                    g.failure("timeout");
                }
                return Err(Error::Other(format!(
                    "Edit operation timed out after {}ms (possible DoS attempt via fuzzy matching)",
                    self.config.edit_timeout_ms
                )));
            }
        };

        // Record edit metrics
        if let Some(metrics) = get_metrics() {
            // Use blocks_applied to estimate successful matches
            // We can't distinguish fuzzy vs exact without additional tracking in EditResult
            let applied = result.blocks_applied as u64;
            metrics.record_edit(blocks.len() as u64, 0, applied);
        }

        if !dry_run && result.success {
            // Apply blocks again with timeout (already validated, should be fast)
            let edit_engine = self.edit_engine.clone();
            let content_clone = current_content.clone();
            let blocks_clone = blocks.clone();

            let apply_result = tokio::time::timeout(
                edit_timeout,
                tokio::task::spawn_blocking(move || {
                    edit_engine.apply_blocks(&content_clone, &blocks_clone)
                }),
            )
            .await;

            let new_content = match apply_result {
                Ok(Ok(Ok((content, _, _)))) => content,
                Ok(Ok(Err(e))) => {
                    if let Some(g) = guard {
                        g.failure("apply_error");
                    }
                    return Err(e);
                }
                Ok(Err(e)) => {
                    if let Some(g) = guard {
                        g.failure("spawn_error");
                    }
                    return Err(Error::Other(format!("Apply task panicked: {}", e)));
                }
                Err(_) => {
                    if let Some(g) = guard {
                        g.failure("timeout");
                    }
                    return Err(Error::Other(format!(
                        "Apply operation timed out after {}ms",
                        self.config.edit_timeout_ms
                    )));
                }
            };

            // Use proper async file writing with explicit flush
            let write_result = async {
                let mut file = tokio::fs::File::create(&resolved)
                    .await
                    .map_err(Error::io)?;
                file.write_all(new_content.as_bytes())
                    .await
                    .map_err(Error::io)?;
                file.flush().await.map_err(Error::io)?;
                file.sync_all().await.map_err(Error::io)?;
                Ok::<(), Error>(())
            }
            .await;

            if let Err(e) = write_result {
                if let Some(g) = guard {
                    g.failure("write_error");
                }
                return Err(e);
            }

            if let Some(metrics) = get_metrics() {
                metrics.record_file_io("edit_file", new_content.len() as u64, true);
            }
        }

        if let Some(g) = guard {
            g.success();
        }
        Ok(result)
    }

    /// Delete file (idempotent - succeeds if file doesn't exist)
    #[instrument(skip(self), fields(path = %path))]
    pub async fn delete_file(&self, path: &str) -> Result<DeleteResult> {
        self.check_rate_limit().await?;
        let resolved = self.resolve_path(path)?;

        if !resolved.exists() {
            // Idempotent: return success with already_deleted flag
            return Ok(DeleteResult {
                path: path.to_string(),
                deleted: false,
                already_deleted: true,
            });
        }

        tokio::fs::remove_file(&resolved).await.map_err(Error::io)?;

        Ok(DeleteResult {
            path: path.to_string(),
            deleted: true,
            already_deleted: false,
        })
    }

    /// Move/rename file
    #[instrument(skip(self), fields(from = %from, to = %to))]
    pub async fn move_file(&self, from: &str, to: &str) -> Result<()> {
        self.check_rate_limit().await?;
        let from_path = self.resolve_path(from)?;
        let to_path = self.resolve_path(to)?;

        if !from_path.exists() {
            return Err(Error::file_not_found(from_path));
        }

        if let Some(parent) = to_path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(Error::io)?;
        }

        tokio::fs::rename(&from_path, &to_path)
            .await
            .map_err(Error::io)
    }

    /// Copy file
    #[instrument(skip(self), fields(from = %from, to = %to))]
    pub async fn copy_file(&self, from: &str, to: &str) -> Result<()> {
        self.check_rate_limit().await?;
        let from_path = self.resolve_path(from)?;
        let to_path = self.resolve_path(to)?;

        if !from_path.exists() {
            return Err(Error::file_not_found(from_path));
        }

        if let Some(parent) = to_path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(Error::io)?;
        }

        tokio::fs::copy(&from_path, &to_path)
            .await
            .map_err(Error::io)?;

        Ok(())
    }

    /// List directory contents
    pub async fn list_directory(&self, path: &str) -> Result<Vec<String>> {
        self.check_rate_limit().await?;
        let resolved = self.resolve_path(path)?;

        if !resolved.is_dir() {
            return Err(Error::Other(format!("{:?} is not a directory", resolved)));
        }

        let mut entries = Vec::new();
        let mut read_dir = tokio::fs::read_dir(&resolved).await.map_err(Error::io)?;

        while let Some(entry) = read_dir.next_entry().await.map_err(Error::io)? {
            if let Some(name) = entry.file_name().to_str() {
                entries.push(name.to_string());
            }
        }

        entries.sort();
        Ok(entries)
    }

    /// Create directory (idempotent)
    pub async fn create_directory(&self, path: &str) -> Result<CreateDirResult> {
        self.check_rate_limit().await?;
        let resolved = self.resolve_path(path)?;

        if resolved.exists() && resolved.is_dir() {
            return Ok(CreateDirResult {
                path: path.to_string(),
                created: false,
                already_exists: true,
            });
        }

        tokio::fs::create_dir_all(&resolved)
            .await
            .map_err(Error::io)?;

        Ok(CreateDirResult {
            path: path.to_string(),
            created: true,
            already_exists: false,
        })
    }

    /// Check if path exists
    pub async fn exists(&self, path: &str) -> Result<bool> {
        let resolved = self.resolve_path(path)?;
        Ok(resolved.exists())
    }

    /// Check if path is a file
    pub async fn is_file(&self, path: &str) -> Result<bool> {
        let resolved = self.resolve_path(path)?;
        Ok(resolved.is_file())
    }

    /// Check if path is a directory
    pub async fn is_directory(&self, path: &str) -> Result<bool> {
        let resolved = self.resolve_path(path)?;
        Ok(resolved.is_dir())
    }

    // ==================== History Management (Persistent) ====================

    /// Run snapshot expiration policy to clean up old snapshots
    ///
    /// This is automatically called every 100 snapshot operations, but can be
    /// called manually if needed.
    pub async fn run_snapshot_expiration(&self) -> Result<usize> {
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            let deleted = store
                .run_expiration_policy_async(
                    self.config.snapshot_max_age_secs,
                    self.config.snapshot_max_per_file,
                    self.config.snapshot_max_total,
                )
                .await?;

            if deleted > 0 {
                debug!("Snapshot expiration: purged {} old snapshots", deleted);
            }
            Ok(deleted)
        } else {
            Ok(0)
        }
    }

    /// Get snapshot storage statistics
    pub async fn snapshot_stats(&self) -> Result<SnapshotStats> {
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            let this = store.clone();
            let (count, size) = tokio::task::spawn_blocking(move || {
                let count = this.snapshot_count().unwrap_or(0);
                let size = this.storage_size().unwrap_or(0);
                (count, size)
            })
            .await
            .map_err(|e| Error::Other(format!("spawn_blocking failed: {}", e)))?;

            Ok(SnapshotStats {
                total_count: count,
                storage_size_bytes: size,
                max_age_secs: self.config.snapshot_max_age_secs,
                max_per_file: self.config.snapshot_max_per_file,
                max_total: self.config.snapshot_max_total,
            })
        } else {
            Ok(SnapshotStats::default())
        }
    }

    /// Create a snapshot of file content for rollback (persistent)
    #[instrument(skip(self), fields(path = %path))]
    pub async fn snapshot(&self, path: &str, message: Option<String>) -> Result<String> {
        let guard = get_metrics().map(|m| m.operation_start("snapshot"));

        self.check_rate_limit().await?;
        let content = self.read_file(path).await?;
        let content_size = content.len() as u64;

        // Try persistent storage first (async to avoid blocking)
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            let result = store
                .save_snapshot_async(path.to_string(), content.clone(), message.clone())
                .await;
            if result.is_ok() {
                if let Some(metrics) = get_metrics() {
                    metrics.record_snapshot_created(content_size);
                }
                if let Some(g) = guard {
                    g.success();
                }

                // Periodic expiration: run every 100 snapshots
                // Use Acquire/Release ordering for proper synchronization
                let count = self
                    .snapshot_counter
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                if count > 0 && count.is_multiple_of(100) {
                    // Use compare_exchange to ensure only one expiration task runs at a time
                    // This prevents multiple concurrent snapshots from spawning duplicate tasks
                    if self
                        .expiration_running
                        .compare_exchange(
                            false,
                            true,
                            std::sync::atomic::Ordering::AcqRel,
                            std::sync::atomic::Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        // We won the race - spawn expiration task
                        let self_clone = self.clone();
                        tokio::spawn(async move {
                            let result = self_clone.run_snapshot_expiration().await;
                            // Clear the flag when done, regardless of result
                            self_clone
                                .expiration_running
                                .store(false, std::sync::atomic::Ordering::Release);
                            if let Err(e) = result {
                                warn!("Snapshot expiration failed: {}", e);
                            }
                        });
                    }
                    // Else: another task is already running, skip this one
                }
            } else if let Some(g) = guard {
                g.failure("storage_error");
            }
            return result;
        }

        // Fall back to in-memory storage
        let mut histories = self
            .histories
            .write()
            .map_err(|e| Error::Other(format!("Lock poisoned: {}", e)))?;
        let history = histories.entry(path.to_string()).or_default();
        let hash = history.snapshot(&content, message);

        if let Some(metrics) = get_metrics() {
            metrics.record_snapshot_created(content_size);
        }
        if let Some(g) = guard {
            g.success();
        }
        Ok(hash)
    }

    /// Rollback file to a previous snapshot
    #[instrument(skip(self), fields(path = %path, hash = %hash))]
    pub async fn rollback(&self, path: &str, hash: &str) -> Result<()> {
        let guard = get_metrics().map(|m| m.operation_start("rollback"));

        self.check_rate_limit().await?;

        // Try persistent storage first (async to avoid blocking)
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        let content = if let Some(store) = store_opt {
            store
                .get_snapshot_async(path.to_string(), hash.to_string())
                .await
                .ok()
        } else {
            None
        };

        let content = if let Some(c) = content {
            c
        } else {
            // Fall back to in-memory storage
            let histories = match self.histories.read() {
                Ok(h) => h,
                Err(e) => {
                    if let Some(g) = guard {
                        g.failure("lock_poisoned");
                    }
                    return Err(Error::Other(format!("Lock poisoned: {}", e)));
                }
            };
            let history = match histories.get(path) {
                Some(h) => h,
                None => {
                    if let Some(g) = guard {
                        g.failure("no_history");
                    }
                    return Err(Error::Other(format!("No history found for file: {}", path)));
                }
            };
            match history.rollback_to(hash) {
                Ok(c) => c,
                Err(e) => {
                    if let Some(g) = guard {
                        g.failure("rollback_error");
                    }
                    return Err(e);
                }
            }
        };

        let result = self.write_file(path, &content).await;
        if result.is_ok() {
            if let Some(metrics) = get_metrics() {
                metrics.record_snapshot_restored();
            }
            if let Some(g) = guard {
                g.success();
            }
        }
        result
    }

    /// List all snapshots for a file
    pub async fn list_snapshots(&self, path: &str) -> Result<Vec<SnapshotInfo>> {
        // Try persistent storage first (async to avoid blocking)
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            return store.list_snapshots_async(path.to_string()).await;
        }

        // Fall back to in-memory storage
        let histories = self
            .histories
            .read()
            .map_err(|e| Error::Other(format!("Lock poisoned: {}", e)))?;
        let history = histories
            .get(path)
            .ok_or_else(|| Error::Other(format!("No history found for file: {}", path)))?;
        Ok(history.list_snapshots())
    }

    /// Clear history for a specific file
    pub async fn clear_history(&self, path: &str) -> Result<()> {
        // Clear from persistent storage (async to avoid blocking)
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            store.clear_snapshots_async(path.to_string()).await?;
        }

        // Clear from in-memory storage
        if let Ok(mut histories) = self.histories.write() {
            histories.remove(path);
        }
        Ok(())
    }

    // ==================== Batch Operations ====================

    /// Perform multiple read operations in a batch
    pub async fn batch_read(&self, paths: Vec<String>) -> Result<BatchReadResponse> {
        if paths.len() > self.config.max_batch_files {
            return Err(Error::Other(format!(
                "Batch size {} exceeds maximum {}",
                paths.len(),
                self.config.max_batch_files
            )));
        }

        let mut results = Vec::with_capacity(paths.len());

        for path in paths {
            let result = match self.read_file(&path).await {
                Ok(content) => {
                    let hash = compute_hash(&content);
                    BatchReadResult {
                        path,
                        success: true,
                        content: Some(content),
                        hash: Some(hash),
                        error: None,
                    }
                }
                Err(e) => BatchReadResult {
                    path,
                    success: false,
                    content: None,
                    hash: None,
                    error: Some(e.to_string()),
                },
            };
            results.push(result);
        }

        let summary = BatchSummary::from_results(&results, |r| r.success);
        Ok(BatchReadResponse { results, summary })
    }

    /// Perform multiple edit/write/delete operations in a batch
    pub async fn batch_edit(&self, operations: Vec<BatchEditOp>) -> Result<BatchEditResponse> {
        if operations.len() > self.config.max_batch_files {
            return Err(Error::Other(format!(
                "Batch size {} exceeds maximum {}",
                operations.len(),
                self.config.max_batch_files
            )));
        }

        let mut results = Vec::with_capacity(operations.len());

        for (idx, op) in operations.into_iter().enumerate() {
            let result = match op {
                BatchEditOp::Edit {
                    path,
                    edits,
                    expected_hash,
                    dry_run,
                } => {
                    match self
                        .edit_file(&path, &edits, expected_hash.as_deref(), dry_run)
                        .await
                    {
                        Ok(edit_result) => BatchEditResult {
                            operation_index: idx,
                            success: true,
                            path: path.clone(),
                            operation_type: "edit".to_string(),
                            error: None,
                            edit_result: Some(edit_result),
                        },
                        Err(e) => BatchEditResult {
                            operation_index: idx,
                            success: false,
                            path: path.clone(),
                            operation_type: "edit".to_string(),
                            error: Some(e.to_string()),
                            edit_result: None,
                        },
                    }
                }
                BatchEditOp::Write { path, content } => {
                    match self.write_file(&path, &content).await {
                        Ok(_) => BatchEditResult {
                            operation_index: idx,
                            success: true,
                            path: path.clone(),
                            operation_type: "write".to_string(),
                            error: None,
                            edit_result: None,
                        },
                        Err(e) => BatchEditResult {
                            operation_index: idx,
                            success: false,
                            path: path.clone(),
                            operation_type: "write".to_string(),
                            error: Some(e.to_string()),
                            edit_result: None,
                        },
                    }
                }
                BatchEditOp::Delete { path } => match self.delete_file(&path).await {
                    Ok(_) => BatchEditResult {
                        operation_index: idx,
                        success: true,
                        path: path.clone(),
                        operation_type: "delete".to_string(),
                        error: None,
                        edit_result: None,
                    },
                    Err(e) => BatchEditResult {
                        operation_index: idx,
                        success: false,
                        path: path.clone(),
                        operation_type: "delete".to_string(),
                        error: Some(e.to_string()),
                        edit_result: None,
                    },
                },
            };
            results.push(result);
        }

        let summary = BatchSummary::from_results(&results, |r| r.success);
        Ok(BatchEditResponse { results, summary })
    }

    // ==================== 3-Way Merge (Using Core Engine) ====================

    /// Merge file with proper 3-way merge
    pub async fn merge_file(
        &self,
        path: &str,
        base_hash: &str,
        their_content: &str,
    ) -> Result<MergeResult> {
        let guard = get_metrics().map(|m| m.operation_start("merge_file"));

        // Get the base version from history (async to avoid blocking)
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        let persistent_content = if let Some(store) = store_opt {
            store
                .get_snapshot_async(path.to_string(), base_hash.to_string())
                .await
                .ok()
        } else {
            None
        };

        let base_content = if let Some(c) = persistent_content {
            c
        } else {
            // Fall back to in-memory
            let histories = match self.histories.read() {
                Ok(h) => h,
                Err(e) => {
                    if let Some(g) = guard {
                        g.failure("lock_poisoned");
                    }
                    return Err(Error::Other(format!("Lock poisoned: {}", e)));
                }
            };
            let history = match histories.get(path) {
                Some(h) => h,
                None => {
                    if let Some(g) = guard {
                        g.failure("no_history");
                    }
                    return Err(Error::Other(format!("No history found for file: {}", path)));
                }
            };
            match history.rollback_to(base_hash) {
                Ok(c) => c,
                Err(e) => {
                    if let Some(g) = guard {
                        g.failure("base_not_found");
                    }
                    return Err(e);
                }
            }
        };

        // Get current version (ours)
        let our_content = self.read_file(path).await?;

        // Perform 3-way merge using the core engine
        let core_result =
            match self
                .edit_engine
                .three_way_merge(&base_content, &our_content, their_content)
            {
                Ok(r) => r,
                Err(e) => {
                    if let Some(g) = guard {
                        g.failure("merge_error");
                    }
                    return Err(e);
                }
            };

        // Record conflict metrics
        if let Some(metrics) = get_metrics() {
            for _ in 0..core_result.conflicts {
                metrics.record_merge_conflict();
            }
        }

        // Write merged result if successful
        if core_result.success {
            self.write_file(path, &core_result.merged_content).await?;
        }

        if let Some(g) = guard {
            g.success();
        }
        Ok(MergeResult {
            success: core_result.success,
            merged_content: core_result.merged_content,
            conflicts: core_result.conflicts,
            base_hash: core_result.base_hash,
            new_hash: core_result.new_hash,
        })
    }

    // ==================== Search Tools ====================

    /// Search for a pattern in a file using SIMD-accelerated stringzilla
    pub async fn find_in_file(&self, path: &str, pattern: &str) -> Result<Vec<SearchMatch>> {
        use stringzilla::StringZilla;

        if pattern.is_empty() {
            return Ok(Vec::new());
        }

        let content = self.read_file(path).await?;

        if content.is_empty() {
            return Ok(Vec::new());
        }

        let mut matches = Vec::new();
        let mut offset = 0;

        while offset < content.len() {
            if let Some(pos) = content[offset..].sz_find(pattern) {
                let absolute_pos = offset + pos;

                let line = content[..absolute_pos].matches('\n').count() + 1;
                let line_start = content[..absolute_pos]
                    .rfind('\n')
                    .map(|p| p + 1)
                    .unwrap_or(0);
                let column = absolute_pos - line_start + 1;

                let context_start = absolute_pos.saturating_sub(50);
                let context_end = (absolute_pos + pattern.len() + 50).min(content.len());
                let context = content[context_start..context_end].to_string();

                matches.push(SearchMatch {
                    line,
                    column,
                    byte_offset: absolute_pos,
                    context,
                });

                offset = absolute_pos + pattern.len();
            } else {
                break;
            }
        }

        Ok(matches)
    }

    /// Search for pattern across multiple files in a directory
    pub async fn find_in_files(
        &self,
        pattern: &str,
        directory: &str,
        glob_pattern: Option<String>,
        max_depth: Option<usize>,
    ) -> Result<Vec<FileSearchResult>> {
        use stringzilla::StringZilla;

        if pattern.is_empty() {
            return Ok(Vec::new());
        }

        let max_depth = max_depth.unwrap_or(5).min(self.config.max_depth);
        let mut results = Vec::new();

        let files = self
            .list_files_recursive(
                glob_pattern,
                Some(ListFilesOptions {
                    max_depth: Some(max_depth),
                    ..Default::default()
                }),
            )
            .await?;

        let resolved_dir = self.resolve_path(directory)?;

        for file_path in files {
            let full_path = resolved_dir.join(&file_path);
            let relative_path = full_path
                .strip_prefix(&self.working_dir)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| file_path.clone());

            match tokio::fs::read_to_string(&full_path).await {
                Ok(content) => {
                    let mut matches = Vec::new();
                    let mut offset = 0;

                    while offset < content.len() {
                        if let Some(pos) = content[offset..].sz_find(pattern) {
                            let absolute_pos = offset + pos;

                            let line = content[..absolute_pos].matches('\n').count() + 1;
                            let line_start = content[..absolute_pos]
                                .rfind('\n')
                                .map(|p| p + 1)
                                .unwrap_or(0);
                            let column = absolute_pos - line_start + 1;

                            let context_start = absolute_pos.saturating_sub(50);
                            let context_end =
                                (absolute_pos + pattern.len() + 50).min(content.len());
                            let context = content[context_start..context_end].to_string();

                            matches.push(SearchMatch {
                                line,
                                column,
                                byte_offset: absolute_pos,
                                context,
                            });

                            offset = absolute_pos + pattern.len();
                        } else {
                            break;
                        }
                    }

                    if !matches.is_empty() {
                        results.push(FileSearchResult {
                            path: relative_path,
                            matches,
                        });
                    }
                }
                Err(_) => continue,
            }
        }

        Ok(results)
    }

    // ==================== Patch Operations (Using diffy) ====================

    /// Create a unified diff patch using diffy
    pub async fn create_patch(&self, path: &str, new_content: &str) -> Result<String> {
        let old_content = self.read_file(path).await?;
        Ok(self
            .edit_engine
            .create_patch(&old_content, new_content, path))
    }

    /// Apply a unified diff patch using diffy
    pub async fn apply_patch(&self, path: &str, patch: &str) -> Result<ApplyPatchResult> {
        let old_content = self.read_file(path).await?;
        let old_hash = compute_hash(&old_content);

        let new_content = self.edit_engine.apply_patch(&old_content, patch)?;
        let new_hash = compute_hash(&new_content);

        self.write_file(path, &new_content).await?;

        Ok(ApplyPatchResult {
            success: true,
            old_hash,
            new_hash,
            lines_added: new_content
                .lines()
                .count()
                .saturating_sub(old_content.lines().count()),
            lines_removed: old_content
                .lines()
                .count()
                .saturating_sub(new_content.lines().count()),
        })
    }

    // ==================== Diff Tools ====================

    /// Generate a unified diff between two files using diffy
    pub async fn diff_files(&self, path1: &str, path2: &str) -> Result<String> {
        let content1 = self.read_file(path1).await?;
        let content2 = self.read_file(path2).await?;

        use diffy::create_patch;
        let patch = create_patch(&content1, &content2);
        Ok(patch.to_string())
    }

    /// Diff a file against a specific snapshot
    pub async fn diff_versions(&self, path: &str, hash1: &str, hash2: &str) -> Result<String> {
        // Get store reference once for both lookups (async to avoid blocking)
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        // Get content for hash1
        let persistent_content1 = if let Some(ref store) = store_opt {
            store
                .get_snapshot_async(path.to_string(), hash1.to_string())
                .await
                .ok()
        } else {
            None
        };

        let content1 = if let Some(c) = persistent_content1 {
            c
        } else {
            let histories = self
                .histories
                .read()
                .map_err(|e| Error::Other(format!("Lock poisoned: {}", e)))?;
            let history = histories
                .get(path)
                .ok_or_else(|| Error::Other(format!("No history found for file: {}", path)))?;
            history.rollback_to(hash1)?
        };

        // Get content for hash2
        let persistent_content2 = if let Some(ref store) = store_opt {
            store
                .get_snapshot_async(path.to_string(), hash2.to_string())
                .await
                .ok()
        } else {
            None
        };

        let content2 = if let Some(c) = persistent_content2 {
            c
        } else {
            let histories = self
                .histories
                .read()
                .map_err(|e| Error::Other(format!("Lock poisoned: {}", e)))?;
            let history = histories
                .get(path)
                .ok_or_else(|| Error::Other(format!("No history found for file: {}", path)))?;
            history.rollback_to(hash2)?
        };

        use diffy::create_patch;
        let patch = create_patch(&content1, &content2);
        Ok(patch.to_string())
    }

    // ==================== File Metadata Tools ====================

    /// Get file statistics and metadata
    pub async fn file_stats(&self, path: &str) -> Result<FileStats> {
        let resolved = self.resolve_path(path)?;

        if !resolved.exists() {
            return Err(Error::file_not_found(resolved));
        }

        let metadata = tokio::fs::metadata(&resolved).await.map_err(Error::io)?;

        Ok(FileStats {
            size: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            is_readonly: metadata.permissions().readonly(),
            is_file: metadata.is_file(),
            is_dir: metadata.is_dir(),
        })
    }

    /// Generate a directory tree view
    pub async fn tree(&self, path: &str, max_depth: Option<usize>) -> Result<TreeNode> {
        let max_depth = max_depth.unwrap_or(3).min(self.config.max_depth);
        self.build_tree_recursive(path, 0, max_depth).await
    }

    fn build_tree_recursive<'a>(
        &'a self,
        path: &'a str,
        current_depth: usize,
        max_depth: usize,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<TreeNode>> + Send + 'a>> {
        Box::pin(async move {
            let resolved = self.resolve_path(path)?;
            let name = resolved
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(path)
                .to_string();

            if resolved.is_file() {
                return Ok(TreeNode {
                    name,
                    is_file: true,
                    children: None,
                });
            }

            if current_depth >= max_depth {
                return Ok(TreeNode {
                    name,
                    is_file: false,
                    children: Some(vec![]),
                });
            }

            let mut children = Vec::new();
            let mut read_dir = tokio::fs::read_dir(&resolved).await.map_err(Error::io)?;

            while let Some(entry) = read_dir.next_entry().await.map_err(Error::io)? {
                let entry_path = entry.path();
                let relative_path = entry_path.to_str().unwrap_or("");

                if let Ok(child) = self
                    .build_tree_recursive(relative_path, current_depth + 1, max_depth)
                    .await
                {
                    children.push(child);
                }
            }

            children.sort_by(|a, b| a.name.cmp(&b.name));

            Ok(TreeNode {
                name,
                is_file: false,
                children: Some(children),
            })
        })
    }

    // ==================== Git Integration (Proper gix implementation) ====================

    /// Get git status for the working directory using gix
    pub async fn git_status(&self) -> Result<GitStatusInfo> {
        // Try to discover the repository
        let repo = match gix::discover(&self.working_dir) {
            Ok(r) => r,
            Err(_) => {
                // Any discover error means no repo (or not accessible)
                return Ok(GitStatusInfo {
                    is_repo: false,
                    branch: None,
                    modified: Vec::new(),
                    added: Vec::new(),
                    deleted: Vec::new(),
                    untracked: Vec::new(),
                });
            }
        };

        // Get branch name
        let branch = repo
            .head_name()
            .ok()
            .flatten()
            .map(|name| name.shorten().to_string());

        let mut modified = Vec::new();
        let added = Vec::new();
        let mut deleted = Vec::new();
        let mut untracked = Vec::new();

        // Use gix status API for high-performance, accurate status
        if let Ok(status_platform) = repo.status(gix::progress::Discard) {
            // Configure to show untracked files
            let status_platform = status_platform.index_worktree_options_mut(|opts| {
                opts.dirwalk_options = repo.dirwalk_options().ok();
            });

            // Index vs Worktree (Modified, Deleted, Untracked)
            // Use the combined iterator approach if available, otherwise just worktree
            if let Ok(mut index_worktree_iter) =
                status_platform.into_index_worktree_iter(Vec::new())
            {
                for item in index_worktree_iter.by_ref().flatten() {
                    let path = item.rela_path().to_string();
                    if path.starts_with(".git") {
                        continue;
                    }

                    if let Some(summary) = item.summary() {
                        use gix::status::index_worktree::iter::Summary;
                        match summary {
                            Summary::Modified | Summary::TypeChange => {
                                if !modified.contains(&path) {
                                    modified.push(path);
                                }
                            }
                            Summary::Added => {
                                if !untracked.contains(&path) {
                                    untracked.push(path);
                                }
                            }
                            Summary::Removed => {
                                if !deleted.contains(&path) {
                                    deleted.push(path);
                                }
                            }
                            Summary::Renamed | Summary::Copied => {
                                if !modified.contains(&path) {
                                    modified.push(path);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        // Deduplicate and sort
        modified.sort();
        modified.dedup();
        deleted.sort();
        untracked.sort();

        Ok(GitStatusInfo {
            is_repo: true,
            branch,
            modified,
            added,
            deleted,
            untracked,
        })
    }

    // ==================== Workspace Snapshots (Persistent) ====================

    /// Create a workspace-wide snapshot with persistence
    pub async fn create_workspace_snapshot(
        &self,
        message: String,
        filters: Option<Vec<String>>,
    ) -> Result<WorkspaceSnapshot> {
        let files = if let Some(patterns) = filters {
            let mut all_files = Vec::new();
            for pattern in patterns {
                if let Ok(files) = self.list_files_recursive(Some(pattern), None).await {
                    all_files.extend(files);
                }
            }
            all_files.sort();
            all_files.dedup();
            all_files
        } else {
            self.list_files_recursive(None, None).await?
        };

        if files.len() > self.config.max_batch_files {
            return Err(Error::Other(format!(
                "Workspace snapshot would include {} files, exceeding maximum {}",
                files.len(),
                self.config.max_batch_files
            )));
        }

        let mut file_hashes = Vec::new();

        // Snapshot each file
        for file_path in &files {
            if let Ok(hash) = self.snapshot(file_path, Some(message.clone())).await {
                file_hashes.push((file_path.clone(), hash));
            }
        }

        // Create composite hash
        let composite_data: String = file_hashes
            .iter()
            .map(|(p, h)| format!("{}:{}", p, h))
            .collect::<Vec<_>>()
            .join(",");
        let workspace_hash = compute_hash(&composite_data);

        // Save to persistent storage (async to avoid blocking)
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            store
                .save_workspace_snapshot_async(workspace_hash.clone(), message.clone(), file_hashes)
                .await?;
        }

        let timestamp = chrono::Utc::now().to_rfc3339();

        Ok(WorkspaceSnapshot {
            hash: workspace_hash,
            timestamp,
            message,
            file_count: files.len(),
            files,
        })
    }

    /// Restore a workspace snapshot
    pub async fn restore_workspace_snapshot(
        &self,
        workspace_hash: String,
    ) -> Result<serde_json::Value> {
        // Get files from persistent storage (async to avoid blocking)
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        let files = if let Some(store) = store_opt {
            store
                .get_workspace_snapshot_files_async(workspace_hash.clone())
                .await?
        } else {
            return Err(Error::Other(
                "Persistent snapshot storage not available".to_string(),
            ));
        };

        let mut restored = Vec::new();
        let mut errors = Vec::new();

        for (file_path, file_hash) in files {
            match self.rollback(&file_path, &file_hash).await {
                Ok(_) => restored.push(file_path),
                Err(e) => errors.push(format!("{}: {}", file_path, e)),
            }
        }

        Ok(serde_json::json!({
            "success": errors.is_empty(),
            "restored_files": restored,
            "errors": errors,
            "workspace_hash": workspace_hash
        }))
    }

    /// List all workspace snapshots
    pub async fn list_workspace_snapshots(&self) -> Result<Vec<WorkspaceSnapshot>> {
        // Async to avoid blocking the runtime
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            let metas = store.list_workspace_snapshots_async().await?;
            return Ok(metas
                .into_iter()
                .map(|m| WorkspaceSnapshot {
                    hash: m.hash,
                    timestamp: chrono::DateTime::from_timestamp(m.timestamp, 0)
                        .map(|dt| dt.to_rfc3339())
                        .unwrap_or_default(),
                    message: m.message,
                    file_count: m.file_count as usize,
                    files: Vec::new(), // Not loading full file list for performance
                })
                .collect());
        }

        Ok(Vec::new())
    }

    // ==================== UX Tools ====================

    /// Get information about the working directory
    pub async fn get_working_directory(&self) -> Result<WorkingDirInfo> {
        self.validate_working_dir()
    }

    /// List all files recursively with optional filtering
    pub async fn list_files_recursive(
        &self,
        pattern: Option<String>,
        options: Option<ListFilesOptions>,
    ) -> Result<Vec<String>> {
        let opts = options.unwrap_or_default();
        let max_depth = opts.max_depth.unwrap_or(10).min(self.config.max_depth);
        let base_path = &self.working_dir;

        if opts.respect_gitignore {
            let mut builder = WalkBuilder::new(base_path);
            builder
                .hidden(!opts.include_hidden)
                .git_ignore(true)
                .git_exclude(true)
                .max_depth(Some(max_depth));

            let walker = builder.build();
            let mut files = Vec::new();

            for entry in walker {
                match entry {
                    Ok(entry) => {
                        if entry.file_type().is_some_and(|ft| ft.is_file()) {
                            let path = entry.path();

                            if let Some(ref types) = opts.file_types {
                                if let Some(ext) = path.extension() {
                                    let ext_str = ext.to_string_lossy();
                                    if !types.iter().any(|t| t == &ext_str) {
                                        continue;
                                    }
                                } else {
                                    continue;
                                }
                            }

                            if let Some(ref pat) = pattern {
                                let glob = Glob::new(pat).map_err(|e| {
                                    Error::Other(format!("Invalid glob pattern: {}", e))
                                })?;
                                let matcher = glob.compile_matcher();
                                let rel_path = path.strip_prefix(base_path).unwrap_or(path);
                                if !matcher.is_match(rel_path) {
                                    continue;
                                }
                            }

                            if let Ok(rel_path) = path.strip_prefix(base_path) {
                                files.push(rel_path.display().to_string());
                            }
                        }
                    }
                    Err(_) => continue,
                }
            }

            Ok(files)
        } else {
            // Don't follow symlinks to prevent escaping the working directory
            let walker = WalkDir::new(base_path)
                .max_depth(max_depth)
                .follow_links(false);
            let mut files = Vec::new();

            for entry in walker.into_iter().filter_map(|e| e.ok()) {
                if entry.file_type().is_file() {
                    let path = entry.path();

                    if !opts.include_hidden
                        && let Some(file_name) = path.file_name()
                        && file_name.to_string_lossy().starts_with('.')
                    {
                        continue;
                    }

                    if let Some(ref types) = opts.file_types {
                        if let Some(ext) = path.extension() {
                            let ext_str = ext.to_string_lossy();
                            if !types.iter().any(|t| t == &ext_str) {
                                continue;
                            }
                        } else {
                            continue;
                        }
                    }

                    if let Some(ref pat) = pattern {
                        let glob = Glob::new(pat)
                            .map_err(|e| Error::Other(format!("Invalid glob pattern: {}", e)))?;
                        let matcher = glob.compile_matcher();
                        let rel_path = path.strip_prefix(base_path).unwrap_or(path);
                        if !matcher.is_match(rel_path) {
                            continue;
                        }
                    }

                    if let Ok(rel_path) = path.strip_prefix(base_path) {
                        files.push(rel_path.display().to_string());
                    }
                }
            }

            Ok(files)
        }
    }

    /// Find and replace across multiple files
    pub async fn find_and_replace(
        &self,
        pattern: String,
        replacement: String,
        options: Option<FindAndReplaceOptions>,
    ) -> Result<FindAndReplaceResult> {
        let opts = options.unwrap_or_default();

        if pattern.is_empty() {
            return Err(Error::Other("Search pattern cannot be empty".to_string()));
        }

        let mut files_scanned = 0;
        let mut files_modified = 0;
        let mut total_replacements = 0;
        let mut changes = Vec::new();
        let mut errors = Vec::new();

        let mut all_files = Vec::new();
        for path_pattern in &opts.paths {
            match self
                .list_files_recursive(Some(path_pattern.clone()), None)
                .await
            {
                Ok(files) => all_files.extend(files),
                Err(e) => errors.push(format!("Pattern '{}': {}", path_pattern, e)),
            }
        }

        all_files.sort();
        all_files.dedup();

        let max_files = opts.max_files.unwrap_or(self.config.max_batch_files);
        if all_files.len() > max_files {
            all_files.truncate(max_files);
        }

        for file_path in all_files {
            files_scanned += 1;

            let content = match tokio::fs::read_to_string(self.resolve_path(&file_path)?).await {
                Ok(c) => c,
                Err(e) => {
                    errors.push(format!("{}: Failed to read - {}", file_path, e));
                    continue;
                }
            };

            let old_hash = compute_hash(&content);

            let (new_content, replacements) = if opts.regex {
                match regex::Regex::new(&pattern) {
                    Ok(re) => {
                        let replaced = re.replace_all(&content, replacement.as_str());
                        let count = if replaced != content {
                            re.find_iter(&content).count()
                        } else {
                            0
                        };
                        (replaced.into_owned(), count)
                    }
                    Err(e) => {
                        errors.push(format!("Invalid regex: {}", e));
                        break;
                    }
                }
            } else {
                // Perform case-sensitive or case-insensitive replace
                let (replaced, count) = if opts.case_sensitive {
                    let count = content.matches(&pattern).count();
                    if count > 0 {
                        (content.replace(&pattern, &replacement), count)
                    } else {
                        (content, 0)
                    }
                } else {
                    // Case-insensitive: use character-based iteration to avoid
                    // allocating a full lowercase copy of the content.
                    // This is O(n * pattern_len) but avoids O(n) extra memory.
                    let pattern_lower = pattern.to_lowercase();
                    let pattern_char_count = pattern.chars().count();
                    let mut result = String::with_capacity(content.len());
                    let mut remaining = content.as_str();
                    let mut count = 0usize;

                    while !remaining.is_empty() {
                        // Check if remaining starts with pattern (case-insensitive)
                        // Only collect enough chars to compare with pattern
                        let remaining_prefix: String =
                            remaining.chars().take(pattern_char_count).collect();

                        if remaining_prefix.to_lowercase() == pattern_lower {
                            // Found a match - append replacement and skip pattern
                            result.push_str(&replacement);
                            count += 1;
                            // Skip the matched characters in the original
                            let skip_bytes: usize = remaining
                                .chars()
                                .take(pattern_char_count)
                                .map(|c| c.len_utf8())
                                .sum();
                            remaining = &remaining[skip_bytes..];
                        } else {
                            // No match - copy first character and continue
                            if let Some(c) = remaining.chars().next() {
                                result.push(c);
                                remaining = &remaining[c.len_utf8()..];
                            }
                        }
                    }

                    if count > 0 {
                        (result, count)
                    } else {
                        (content, 0)
                    }
                };
                (replaced, count)
            };

            if replacements > 0 {
                let new_hash = compute_hash(&new_content);

                if !opts.dry_run
                    && let Err(e) = self.write_file(&file_path, &new_content).await
                {
                    errors.push(format!("{}: Failed to write - {}", file_path, e));
                    continue;
                }

                files_modified += 1;
                total_replacements += replacements;
                changes.push(FileReplaceChange {
                    path: file_path,
                    replacements,
                    old_hash,
                    new_hash,
                });
            }
        }

        Ok(FindAndReplaceResult {
            success: errors.is_empty(),
            files_scanned,
            files_modified,
            total_replacements,
            changes,
            errors,
        })
    }

    // ==================== Nice-to-Have Tools ====================

    /// Bulk move files matching a pattern
    pub async fn bulk_move(
        &self,
        pattern: String,
        destination: String,
        options: Option<BulkOperationOptions>,
    ) -> Result<BulkOperationResult> {
        let opts = options.unwrap_or_default();
        let files = self.list_files_recursive(Some(pattern), None).await?;

        let max_files = opts
            .max_files
            .unwrap_or(100)
            .min(self.config.max_batch_files);
        let files_to_process = &files[..files.len().min(max_files)];

        let mut operations = Vec::with_capacity(files_to_process.len());
        let mut errors = Vec::new();
        let mut succeeded = 0;
        let mut failed = 0;

        for source_path in files_to_process {
            let source_file_name = PathBuf::from(source_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(source_path)
                .to_string();

            let dest_path = format!("{}/{}", destination.trim_end_matches('/'), source_file_name);

            if opts.create_snapshots && !opts.dry_run {
                let _ = self
                    .snapshot(source_path, Some("Before bulk move".to_string()))
                    .await;
            }

            if !opts.dry_run {
                match self.move_file(source_path, &dest_path).await {
                    Ok(_) => {
                        succeeded += 1;
                        operations.push(BulkOpDetails {
                            source: source_path.clone(),
                            destination: Some(dest_path),
                            success: true,
                            error: None,
                        });
                    }
                    Err(e) => {
                        failed += 1;
                        let error_msg = format!("{}: {}", source_path, e);
                        errors.push(error_msg.clone());
                        operations.push(BulkOpDetails {
                            source: source_path.clone(),
                            destination: Some(dest_path),
                            success: false,
                            error: Some(error_msg),
                        });
                    }
                }
            } else {
                operations.push(BulkOpDetails {
                    source: source_path.clone(),
                    destination: Some(dest_path),
                    success: true,
                    error: None,
                });
                succeeded += 1;
            }
        }

        Ok(BulkOperationResult {
            success: errors.is_empty(),
            files_processed: files_to_process.len(),
            files_succeeded: succeeded,
            files_failed: failed,
            operations,
            errors,
        })
    }

    /// Bulk delete files matching a pattern
    pub async fn bulk_delete(
        &self,
        pattern: String,
        options: Option<BulkOperationOptions>,
    ) -> Result<BulkOperationResult> {
        let opts = options.unwrap_or_default();
        let files = self.list_files_recursive(Some(pattern), None).await?;

        let max_files = opts
            .max_files
            .unwrap_or(100)
            .min(self.config.max_batch_files);
        let files_to_process = &files[..files.len().min(max_files)];

        let mut operations = Vec::with_capacity(files_to_process.len());
        let mut errors = Vec::new();
        let mut succeeded = 0;
        let mut failed = 0;

        for file_path in files_to_process {
            if opts.create_snapshots && !opts.dry_run {
                let _ = self
                    .snapshot(file_path, Some("Before bulk delete".to_string()))
                    .await;
            }

            if !opts.dry_run {
                match self.delete_file(file_path).await {
                    Ok(_) => {
                        succeeded += 1;
                        operations.push(BulkOpDetails {
                            source: file_path.clone(),
                            destination: None,
                            success: true,
                            error: None,
                        });
                    }
                    Err(e) => {
                        failed += 1;
                        let error_msg = format!("{}: {}", file_path, e);
                        errors.push(error_msg.clone());
                        operations.push(BulkOpDetails {
                            source: file_path.clone(),
                            destination: None,
                            success: false,
                            error: Some(error_msg),
                        });
                    }
                }
            } else {
                operations.push(BulkOpDetails {
                    source: file_path.clone(),
                    destination: None,
                    success: true,
                    error: None,
                });
                succeeded += 1;
            }
        }

        Ok(BulkOperationResult {
            success: errors.is_empty(),
            files_processed: files_to_process.len(),
            files_succeeded: succeeded,
            files_failed: failed,
            operations,
            errors,
        })
    }

    /// Find large files over a size threshold
    pub async fn find_large_files(&self, size_threshold_bytes: u64) -> Result<Vec<LargeFileInfo>> {
        let all_files = self.list_files_recursive(None, None).await?;
        let mut large_files = Vec::new();

        for file_path in all_files {
            let resolved = self.resolve_path(&file_path)?;

            if let Ok(metadata) = tokio::fs::metadata(&resolved).await {
                let size = metadata.len();
                if size >= size_threshold_bytes {
                    large_files.push(LargeFileInfo {
                        path: file_path,
                        size_bytes: size,
                        size_human: format_bytes(size),
                    });
                }
            }
        }

        large_files.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));

        Ok(large_files)
    }

    /// Find duplicate files based on content hash
    pub async fn find_duplicates(&self) -> Result<DuplicateFilesResult> {
        let all_files = self.list_files_recursive(None, None).await?;
        let mut hash_map: HashMap<String, Vec<(String, u64)>> = HashMap::new();

        for file_path in all_files {
            let resolved = self.resolve_path(&file_path)?;

            if let Ok(content) = tokio::fs::read(&resolved).await {
                let hash = blake3::hash(&content);
                let hash_str = hash.to_hex().to_string();
                let size = content.len() as u64;

                hash_map
                    .entry(hash_str)
                    .or_default()
                    .push((file_path, size));
            }
        }

        let mut duplicate_groups = Vec::new();
        let mut total_duplicates = 0;
        let mut wasted_space = 0u64;

        for (hash, files_with_size) in hash_map {
            if files_with_size.len() > 1 {
                let size = files_with_size[0].1;
                let files: Vec<String> = files_with_size.into_iter().map(|(f, _)| f).collect();
                let duplicates_count = files.len() - 1;

                total_duplicates += duplicates_count;
                wasted_space =
                    wasted_space.saturating_add(size.saturating_mul(duplicates_count as u64));

                duplicate_groups.push(DuplicateGroup {
                    hash,
                    size_bytes: size,
                    files,
                });
            }
        }

        duplicate_groups.sort_by(|a, b| {
            let waste_a = a
                .size_bytes
                .saturating_mul((a.files.len().saturating_sub(1)) as u64);
            let waste_b = b
                .size_bytes
                .saturating_mul((b.files.len().saturating_sub(1)) as u64);
            waste_b.cmp(&waste_a)
        });

        Ok(DuplicateFilesResult {
            duplicate_groups,
            total_duplicates,
            wasted_space_bytes: wasted_space,
        })
    }

    /// Get a value from a JSON file using JSONPath
    pub async fn json_get(&self, path: String, json_path: String) -> Result<JsonGetResult> {
        let content = self.read_file(&path).await?;

        let json: serde_json::Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                return Ok(JsonGetResult {
                    success: false,
                    value: None,
                    error: Some(format!("Failed to parse JSON: {}", e)),
                });
            }
        };

        let query = match serde_json_path::JsonPath::parse(&json_path) {
            Ok(q) => q,
            Err(e) => {
                return Ok(JsonGetResult {
                    success: false,
                    value: None,
                    error: Some(format!("Invalid JSONPath: {}", e)),
                });
            }
        };

        let results = query.query(&json).all();

        if results.is_empty() {
            Ok(JsonGetResult {
                success: true,
                value: None,
                error: Some("No matches found".to_string()),
            })
        } else if results.len() == 1 {
            Ok(JsonGetResult {
                success: true,
                value: Some(results[0].clone()),
                error: None,
            })
        } else {
            Ok(JsonGetResult {
                success: true,
                value: Some(serde_json::Value::Array(
                    results.into_iter().cloned().collect(),
                )),
                error: None,
            })
        }
    }

    /// Set a value in a JSON file using JSONPath
    pub async fn json_set(
        &self,
        path: String,
        json_path: String,
        value: serde_json::Value,
    ) -> Result<JsonSetResult> {
        let content = self.read_file(&path).await?;
        let old_hash = compute_hash(&content);

        let mut json: serde_json::Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                return Ok(JsonSetResult {
                    success: false,
                    old_hash: old_hash.clone(),
                    new_hash: old_hash,
                    error: Some(format!("Failed to parse JSON: {}", e)),
                });
            }
        };

        let path_parts: Vec<&str> = json_path
            .trim_start_matches('$')
            .trim_start_matches('.')
            .split('.')
            .collect();

        let mut current = &mut json;
        for (i, part) in path_parts.iter().enumerate() {
            if i == path_parts.len() - 1 {
                if let Some(obj) = current.as_object_mut() {
                    obj.insert(part.to_string(), value.clone());
                } else {
                    return Ok(JsonSetResult {
                        success: false,
                        old_hash: old_hash.clone(),
                        new_hash: old_hash,
                        error: Some(format!("Path parent is not an object: {}", json_path)),
                    });
                }
            } else if let Some(obj) = current.as_object_mut() {
                current = obj.entry(part.to_string()).or_insert(serde_json::json!({}));
            } else {
                return Ok(JsonSetResult {
                    success: false,
                    old_hash: old_hash.clone(),
                    new_hash: old_hash,
                    error: Some(format!("Path is not an object: {}", json_path)),
                });
            }
        }

        let new_content = match serde_json::to_string_pretty(&json) {
            Ok(c) => c,
            Err(e) => {
                return Ok(JsonSetResult {
                    success: false,
                    old_hash: old_hash.clone(),
                    new_hash: old_hash,
                    error: Some(format!("Failed to serialize JSON: {}", e)),
                });
            }
        };

        let new_hash = compute_hash(&new_content);

        if let Err(e) = self.write_file(&path, &new_content).await {
            return Ok(JsonSetResult {
                success: false,
                old_hash: old_hash.clone(),
                new_hash: old_hash,
                error: Some(format!("Failed to write file: {}", e)),
            });
        }

        Ok(JsonSetResult {
            success: true,
            old_hash,
            new_hash,
            error: None,
        })
    }

    /// Merge JSON objects or arrays
    pub async fn json_merge(
        &self,
        path: String,
        updates: serde_json::Value,
    ) -> Result<JsonSetResult> {
        let content = self.read_file(&path).await?;
        let old_hash = compute_hash(&content);

        let mut json: serde_json::Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                return Ok(JsonSetResult {
                    success: false,
                    old_hash: old_hash.clone(),
                    new_hash: old_hash,
                    error: Some(format!("Failed to parse JSON: {}", e)),
                });
            }
        };

        match (&mut json, updates) {
            (serde_json::Value::Object(target), serde_json::Value::Object(source)) => {
                for (key, value) in source {
                    target.insert(key, value);
                }
            }
            (serde_json::Value::Array(target), serde_json::Value::Array(mut source)) => {
                target.append(&mut source);
            }
            _ => {
                return Ok(JsonSetResult {
                    success: false,
                    old_hash: old_hash.clone(),
                    new_hash: old_hash,
                    error: Some(
                        "Type mismatch: can only merge object with object or array with array"
                            .to_string(),
                    ),
                });
            }
        }

        let new_content = match serde_json::to_string_pretty(&json) {
            Ok(c) => c,
            Err(e) => {
                return Ok(JsonSetResult {
                    success: false,
                    old_hash: old_hash.clone(),
                    new_hash: old_hash,
                    error: Some(format!("Failed to serialize JSON: {}", e)),
                });
            }
        };

        let new_hash = compute_hash(&new_content);

        if let Err(e) = self.write_file(&path, &new_content).await {
            return Ok(JsonSetResult {
                success: false,
                old_hash: old_hash.clone(),
                new_hash: old_hash,
                error: Some(format!("Failed to write file: {}", e)),
            });
        }

        Ok(JsonSetResult {
            success: true,
            old_hash,
            new_hash,
            error: None,
        })
    }

    // ==================== Partial File Read Operations for Large Files ====================

    /// Read a byte range from a file without loading the entire file
    ///
    /// This is memory-efficient for large files as it only reads the requested bytes.
    #[instrument(skip(self), fields(path = %path, start = start, end = end))]
    pub async fn read_file_range(
        &self,
        path: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<PartialReadResult> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};

        let resolved = self.resolve_path(path)?;
        if !resolved.exists() {
            return Err(Error::file_not_found(resolved));
        }

        let metadata = tokio::fs::metadata(&resolved).await.map_err(Error::io)?;
        let file_size = metadata.len();

        // Clamp range to file bounds
        let actual_start = start.min(file_size);
        let actual_end = end.unwrap_or(file_size).min(file_size);

        if actual_start >= actual_end {
            return Ok(PartialReadResult {
                content: String::new(),
                start_byte: actual_start,
                end_byte: actual_end,
                total_size: file_size,
                truncated: false,
            });
        }

        // Safely convert to usize with overflow check
        let read_len =
            usize::try_from(actual_end - actual_start).map_err(|_| Error::InvalidInput {
                message: format!(
                    "Read range {} bytes exceeds maximum addressable size",
                    actual_end - actual_start
                ),
            })?;

        let mut file = tokio::fs::File::open(&resolved).await.map_err(Error::io)?;
        file.seek(std::io::SeekFrom::Start(actual_start))
            .await
            .map_err(Error::io)?;

        let mut buffer = vec![0u8; read_len];
        file.read_exact(&mut buffer).await.map_err(Error::io)?;

        // Try to convert to string, handling potential mid-character boundaries
        let content = String::from_utf8_lossy(&buffer).to_string();

        Ok(PartialReadResult {
            content,
            start_byte: actual_start,
            end_byte: actual_start + read_len as u64,
            total_size: file_size,
            truncated: actual_end < file_size,
        })
    }

    /// Read specific line range from a file
    ///
    /// Lines are 1-indexed. Returns lines [start_line, end_line] inclusive.
    /// This is memory-efficient as it streams through the file without loading it entirely.
    #[instrument(skip(self), fields(path = %path, start_line = start_line, end_line = end_line))]
    pub async fn read_file_lines(
        &self,
        path: &str,
        start_line: usize,
        end_line: Option<usize>,
    ) -> Result<PartialReadResult> {
        use tokio::io::{AsyncBufReadExt, BufReader};

        // Validate start_line is >= 1 (1-indexed)
        if start_line == 0 {
            return Err(Error::InvalidInput {
                message: "start_line must be >= 1 (lines are 1-indexed)".to_string(),
            });
        }

        // Validate line numbers aren't unreasonably large (prevent resource exhaustion)
        const MAX_LINE_NUMBER: usize = 1_000_000_000; // 1 billion lines max
        if start_line > MAX_LINE_NUMBER || end_line.is_some_and(|e| e > MAX_LINE_NUMBER) {
            return Err(Error::InvalidInput {
                message: format!(
                    "Line number exceeds maximum allowed value of {}",
                    MAX_LINE_NUMBER
                ),
            });
        }

        let resolved = self.resolve_path(path)?;
        if !resolved.exists() {
            return Err(Error::file_not_found(resolved));
        }

        let metadata = tokio::fs::metadata(&resolved).await.map_err(Error::io)?;
        let file_size = metadata.len();

        let file = tokio::fs::File::open(&resolved).await.map_err(Error::io)?;
        let mut reader = BufReader::new(file);

        let mut result_lines = Vec::new();
        let mut current_line = 1usize;
        let mut line_buf = String::new();
        let mut start_byte = 0u64;
        let mut end_byte = 0u64;
        let mut found_start = false;

        let target_end = end_line.unwrap_or(usize::MAX);

        // Track byte position manually to avoid stream_position() calls and potential errors
        let mut byte_pos = 0u64;

        loop {
            line_buf.clear();
            match reader.read_line(&mut line_buf).await {
                Ok(0) => break, // EOF
                Ok(bytes_read) => {
                    if current_line >= start_line && current_line <= target_end {
                        if !found_start {
                            found_start = true;
                            start_byte = byte_pos;
                        }
                        result_lines.push(line_buf.clone());
                        end_byte = byte_pos + bytes_read as u64;
                    }

                    byte_pos += bytes_read as u64;

                    if current_line > target_end {
                        break;
                    }

                    current_line += 1;
                }
                Err(e) => return Err(Error::io(e)),
            }
        }

        let content = result_lines.join("");
        let total_lines = current_line - 1;

        Ok(PartialReadResult {
            content,
            start_byte,
            end_byte,
            total_size: file_size,
            truncated: end_line.is_some_and(|el| el < total_lines),
        })
    }

    /// Read the first N lines of a file (memory-efficient head operation)
    #[instrument(skip(self), fields(path = %path, lines = lines))]
    pub async fn read_file_head(&self, path: &str, lines: usize) -> Result<PartialReadResult> {
        self.read_file_lines(path, 1, Some(lines)).await
    }

    /// Read the last N lines of a file (memory-efficient tail operation)
    ///
    /// Note: For very large files, this reads backwards from the end which is efficient.
    #[instrument(skip(self), fields(path = %path, lines = lines))]
    pub async fn read_file_tail(&self, path: &str, lines: usize) -> Result<PartialReadResult> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};

        let resolved = self.resolve_path(path)?;
        if !resolved.exists() {
            return Err(Error::file_not_found(resolved));
        }

        let metadata = tokio::fs::metadata(&resolved).await.map_err(Error::io)?;
        let file_size = metadata.len();

        if file_size == 0 || lines == 0 {
            return Ok(PartialReadResult {
                content: String::new(),
                start_byte: 0,
                end_byte: 0,
                total_size: file_size,
                truncated: false,
            });
        }

        let mut file = tokio::fs::File::open(&resolved).await.map_err(Error::io)?;

        // Read backwards in chunks to find line boundaries
        const CHUNK_SIZE: u64 = 8192;
        let mut newline_positions = Vec::new();
        let mut pos = file_size;

        while pos > 0 && newline_positions.len() <= lines {
            let chunk_start = pos.saturating_sub(CHUNK_SIZE);
            let chunk_len = (pos - chunk_start) as usize;

            file.seek(std::io::SeekFrom::Start(chunk_start))
                .await
                .map_err(Error::io)?;
            let mut buffer = vec![0u8; chunk_len];
            file.read_exact(&mut buffer).await.map_err(Error::io)?;

            // Find newlines in reverse order
            for (i, &byte) in buffer.iter().enumerate().rev() {
                if byte == b'\n' {
                    newline_positions.push(chunk_start + i as u64);
                    if newline_positions.len() > lines {
                        break;
                    }
                }
            }

            pos = chunk_start;
        }

        // Determine start position (use safe indexing)
        let start_byte = newline_positions
            .get(lines)
            .map(|&pos| pos + 1)
            .unwrap_or(0);

        // Read the content
        file.seek(std::io::SeekFrom::Start(start_byte))
            .await
            .map_err(Error::io)?;
        let read_len =
            usize::try_from(file_size - start_byte).map_err(|_| Error::InvalidInput {
                message: format!(
                    "Tail content {} bytes exceeds maximum addressable size",
                    file_size - start_byte
                ),
            })?;
        let mut buffer = vec![0u8; read_len];
        file.read_exact(&mut buffer).await.map_err(Error::io)?;

        let content = String::from_utf8_lossy(&buffer).to_string();

        Ok(PartialReadResult {
            content,
            start_byte,
            end_byte: file_size,
            total_size: file_size,
            truncated: start_byte > 0,
        })
    }

    /// Get file preview with context (first and last N lines)
    ///
    /// Useful for large files where you want to see the beginning and end.
    #[instrument(skip(self), fields(path = %path))]
    pub async fn read_file_preview(
        &self,
        path: &str,
        head_lines: usize,
        tail_lines: usize,
    ) -> Result<FilePreview> {
        let resolved = self.resolve_path(path)?;
        if !resolved.exists() {
            return Err(Error::file_not_found(resolved));
        }

        let metadata = tokio::fs::metadata(&resolved).await.map_err(Error::io)?;
        let file_size = metadata.len();

        // Count total lines first
        let total_lines = self.count_file_lines(path).await?;

        // If file is small enough, just read it all
        if total_lines <= head_lines + tail_lines {
            let content = tokio::fs::read_to_string(&resolved)
                .await
                .map_err(Error::io)?;
            return Ok(FilePreview {
                head: content.clone(),
                tail: String::new(),
                total_lines,
                total_size: file_size,
                lines_omitted: 0,
            });
        }

        let head_result = self.read_file_head(path, head_lines).await?;
        let tail_result = self.read_file_tail(path, tail_lines).await?;

        let lines_omitted = total_lines
            .saturating_sub(head_lines)
            .saturating_sub(tail_lines);

        Ok(FilePreview {
            head: head_result.content,
            tail: tail_result.content,
            total_lines,
            total_size: file_size,
            lines_omitted,
        })
    }

    /// Count total lines in a file (streams through without loading entire content)
    pub async fn count_file_lines(&self, path: &str) -> Result<usize> {
        use tokio::io::{AsyncBufReadExt, BufReader};

        let resolved = self.resolve_path(path)?;
        if !resolved.exists() {
            return Err(Error::file_not_found(resolved));
        }

        let file = tokio::fs::File::open(&resolved).await.map_err(Error::io)?;
        let mut reader = BufReader::new(file);
        let mut count = 0usize;
        let mut line_buf = String::new();

        loop {
            line_buf.clear();
            match reader.read_line(&mut line_buf).await {
                Ok(0) => break,
                Ok(_) => count += 1,
                Err(e) => return Err(Error::io(e)),
            }
        }

        Ok(count)
    }

    /// Write file in streaming mode (for large content)
    pub async fn write_file_streaming(&self, path: &str, chunks: Vec<String>) -> Result<()> {
        let resolved = self.resolve_path(path)?;

        if let Some(parent) = resolved.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(Error::io)?;
        }

        let mut file = tokio::fs::File::create(&resolved)
            .await
            .map_err(Error::io)?;

        for chunk in chunks {
            file.write_all(chunk.as_bytes()).await.map_err(Error::io)?;
        }

        file.flush().await.map_err(Error::io)?;
        file.sync_all().await.map_err(Error::io)?;

        Ok(())
    }
}

// ==================== Data Types ====================

/// Result of a partial file read operation
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PartialReadResult {
    /// The content read from the file
    pub content: String,
    /// Starting byte offset of the read
    pub start_byte: u64,
    /// Ending byte offset of the read
    pub end_byte: u64,
    /// Total file size in bytes
    pub total_size: u64,
    /// Whether there is more content after the read portion
    pub truncated: bool,
}

/// File preview showing beginning and end of a large file
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FilePreview {
    /// Content from the beginning of the file
    pub head: String,
    /// Content from the end of the file
    pub tail: String,
    /// Total number of lines in the file
    pub total_lines: usize,
    /// Total file size in bytes
    pub total_size: u64,
    /// Number of lines omitted between head and tail
    pub lines_omitted: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DeleteResult {
    pub path: String,
    pub deleted: bool,
    pub already_deleted: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CreateDirResult {
    pub path: String,
    pub created: bool,
    pub already_exists: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SearchMatch {
    pub line: usize,
    pub column: usize,
    pub byte_offset: usize,
    pub context: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileStats {
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
    pub created: Option<std::time::SystemTime>,
    pub is_readonly: bool,
    pub is_file: bool,
    pub is_dir: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TreeNode {
    pub name: String,
    pub is_file: bool,
    pub children: Option<Vec<TreeNode>>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum BatchEditOp {
    Edit {
        path: String,
        edits: String,
        expected_hash: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    Write {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BatchReadResult {
    pub path: String,
    pub success: bool,
    pub content: Option<String>,
    pub hash: Option<String>,
    pub error: Option<String>,
}

/// Summary for batch operations
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BatchSummary {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub all_failed: bool,
}

impl BatchSummary {
    pub fn from_results<T, F: Fn(&T) -> bool>(results: &[T], success_fn: F) -> Self {
        let total = results.len();
        let succeeded = results.iter().filter(|r| success_fn(r)).count();
        let failed = total - succeeded;
        Self {
            total,
            succeeded,
            failed,
            all_failed: total > 0 && failed == total,
        }
    }
}

/// Response for batch read operations with summary
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BatchReadResponse {
    pub results: Vec<BatchReadResult>,
    pub summary: BatchSummary,
}

/// Response for batch edit operations with summary
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BatchEditResponse {
    pub results: Vec<BatchEditResult>,
    pub summary: BatchSummary,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BatchEditResult {
    pub operation_index: usize,
    pub success: bool,
    pub path: String,
    pub operation_type: String,
    pub error: Option<String>,
    pub edit_result: Option<turboedit_core::EditResult>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ApplyPatchResult {
    pub success: bool,
    pub old_hash: String,
    pub new_hash: String,
    pub lines_added: usize,
    pub lines_removed: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MergeResult {
    pub success: bool,
    pub merged_content: String,
    pub conflicts: usize,
    pub base_hash: String,
    pub new_hash: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileSearchResult {
    pub path: String,
    pub matches: Vec<SearchMatch>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WorkingDirInfo {
    pub path: String,
    pub exists: bool,
    pub is_directory: bool,
    pub can_read: bool,
    pub can_write: bool,
    pub canonical_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_store_status: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ListFilesOptions {
    pub max_depth: Option<usize>,
    pub include_hidden: bool,
    pub respect_gitignore: bool,
    pub file_types: Option<Vec<String>>,
}

impl Default for ListFilesOptions {
    fn default() -> Self {
        Self {
            max_depth: None,
            include_hidden: false,
            respect_gitignore: true,
            file_types: None,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FindAndReplaceResult {
    pub success: bool,
    pub files_scanned: usize,
    pub files_modified: usize,
    pub total_replacements: usize,
    pub changes: Vec<FileReplaceChange>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileReplaceChange {
    pub path: String,
    pub replacements: usize,
    pub old_hash: String,
    pub new_hash: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FindAndReplaceOptions {
    pub paths: Vec<String>,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub dry_run: bool,
    pub max_files: Option<usize>,
}

impl Default for FindAndReplaceOptions {
    fn default() -> Self {
        Self {
            paths: vec!["**/*".to_string()],
            case_sensitive: true,
            whole_word: false,
            regex: false,
            dry_run: false,
            max_files: Some(1000),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceSnapshot {
    pub hash: String,
    pub timestamp: String,
    pub message: String,
    pub file_count: usize,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct JsonGetResult {
    pub success: bool,
    pub value: Option<serde_json::Value>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct JsonSetResult {
    pub success: bool,
    pub old_hash: String,
    pub new_hash: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BulkOperationOptions {
    pub dry_run: bool,
    pub max_files: Option<usize>,
    pub create_snapshots: bool,
}

impl Default for BulkOperationOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            max_files: Some(100),
            create_snapshots: true,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BulkOperationResult {
    pub success: bool,
    pub files_processed: usize,
    pub files_succeeded: usize,
    pub files_failed: usize,
    pub operations: Vec<BulkOpDetails>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BulkOpDetails {
    pub source: String,
    pub destination: Option<String>,
    pub success: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LargeFileInfo {
    pub path: String,
    pub size_bytes: u64,
    pub size_human: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DuplicateFilesResult {
    pub duplicate_groups: Vec<DuplicateGroup>,
    pub total_duplicates: usize,
    pub wasted_space_bytes: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DuplicateGroup {
    pub hash: String,
    pub size_bytes: u64,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GitStatusInfo {
    pub is_repo: bool,
    pub branch: Option<String>,
    pub modified: Vec<String>,
    pub added: Vec<String>,
    pub deleted: Vec<String>,
    pub untracked: Vec<String>,
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit_index = 0;

    while size >= 1024.0 && unit_index < UNITS.len() - 1 {
        size /= 1024.0;
        unit_index += 1;
    }

    format!("{:.2} {}", size, UNITS[unit_index])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_path_traversal_protection() {
        let temp_dir = std::env::temp_dir().join("turboedit_test");
        std::fs::create_dir_all(&temp_dir).unwrap();

        let tools = FileTools::new(&temp_dir);

        let result = tools.resolve_path("../../../etc/passwd");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_idempotent_delete() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let tools = FileTools::new(temp_dir.path());

        // Delete non-existent file should succeed with already_deleted flag
        let result = tools.delete_file("nonexistent.txt").await.unwrap();
        assert!(!result.deleted);
        assert!(result.already_deleted);
    }

    #[tokio::test]
    async fn test_idempotent_create_dir() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let tools = FileTools::new(temp_dir.path());

        // First create
        let result1 = tools.create_directory("test_dir").await.unwrap();
        assert!(result1.created);
        assert!(!result1.already_exists);

        // Second create should be idempotent
        let result2 = tools.create_directory("test_dir").await.unwrap();
        assert!(!result2.created);
        assert!(result2.already_exists);
    }

    #[tokio::test]
    async fn test_file_size_limit() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let config = FileToolsConfig {
            max_file_size: 100, // Very small limit for testing
            ..Default::default()
        };
        let tools = FileTools::with_config(temp_dir.path(), config);

        // Create a file larger than the limit
        let large_content = "x".repeat(200);
        std::fs::write(temp_dir.path().join("large.txt"), &large_content).unwrap();

        let result = tools.read_file("large.txt").await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("exceeds maximum"));
    }

    #[tokio::test]
    async fn test_batch_size_limit() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let config = FileToolsConfig {
            max_batch_files: 2,
            ..Default::default()
        };
        let tools = FileTools::with_config(temp_dir.path(), config);

        let paths = vec!["a.txt", "b.txt", "c.txt"]
            .into_iter()
            .map(String::from)
            .collect();

        let result = tools.batch_read(paths).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("exceeds maximum"));
    }

    #[tokio::test]
    async fn test_request_id_generation() {
        let id1 = FileTools::generate_request_id();
        let id2 = FileTools::generate_request_id();

        assert_ne!(id1, id2);
        assert_eq!(id1.len(), 26); // ULID length
    }

    #[tokio::test]
    async fn test_snapshot_store_status() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let tools = FileTools::new(temp_dir.path());

        let status = tools.snapshot_store_status();
        match status {
            SnapshotStoreStatus::Persistent(path) => {
                assert!(path.to_string_lossy().contains(".turboedit"));
            }
            SnapshotStoreStatus::InMemory(reason) => {
                // This is also acceptable if persistent storage fails
                println!("Using in-memory storage: {}", reason);
            }
            SnapshotStoreStatus::Disabled => {
                panic!("Snapshot store should not be disabled");
            }
        }
    }
}
