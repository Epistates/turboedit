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
use crate::roots::{NamedRoot, ResolvedRootPath, RootInfo, RootResolver};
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
    /// Optional storage parent for embedders. The managed db/ subdirectory
    /// defaults to ~/.turboedit/profiles/db/ when this is unset.
    pub snapshot_dir: Option<PathBuf>,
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
    /// Edit operation timeout in milliseconds (default: 30000). Bounds the
    /// caller's wait for CPU-intensive fuzzy matching.
    pub edit_timeout_ms: u64,
    /// Permit runtime root additions through the MCP management tool. Each
    /// addition still requires interactive user confirmation.
    pub allow_runtime_roots: bool,
}

impl Default for FileToolsConfig {
    fn default() -> Self {
        Self {
            max_file_size: 50 * 1024 * 1024, // 50MB
            max_batch_files: 1000,
            max_depth: 20,
            rate_limit_per_second: 100,
            snapshot_dir: None,
            sqlite_wal_mode: true,
            request_timeout_secs: 300,
            enable_metrics: true,
            snapshot_max_age_secs: 7 * 24 * 60 * 60, // 7 days
            snapshot_max_per_file: 100,
            snapshot_max_total: 10000,
            edit_timeout_ms: 30_000, // 30 seconds
            allow_runtime_roots: false,
        }
    }
}

// SnapshotStore + SnapshotStats + SnapshotStoreStatus + WorkspaceSnapshotMeta
// have moved to `crate::snapshot_store`. Re-exported via the crate root.
pub use crate::snapshot_store::{
    SnapshotStats, SnapshotStore, SnapshotStoreStatus, WorkspaceSnapshotMeta,
};

/// File operations manager with persistent snapshot storage
#[derive(Clone)]
pub struct FileTools {
    /// Named filesystem roots and their confinement rules
    roots: RootResolver,
    /// Configuration
    config: FileToolsConfig,
    /// In-memory history managers per file (fallback)
    histories: Arc<RwLock<HashMap<String, HistoryManager>>>,
    /// In-memory content-version index (fallback)
    content_versions: Arc<RwLock<HashMap<String, HashMap<String, String>>>>,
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

/// Write a file atomically by persisting a temporary sibling and renaming it
/// over the destination. Readers see either the previous complete content or
/// the new complete content, never a partially written file.
async fn atomic_write(path: &Path, content: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or_else(|| Error::InvalidInput {
        message: format!("Path has no parent directory: {}", path.display()),
    })?;
    let file_name = path
        .file_name()
        .ok_or_else(|| Error::InvalidInput {
            message: format!("Path does not name a file: {}", path.display()),
        })?
        .to_string_lossy()
        .into_owned();
    let permissions = tokio::fs::metadata(path)
        .await
        .ok()
        .map(|metadata| metadata.permissions());

    let mut temporary = None;
    for _ in 0..16 {
        let candidate = parent.join(format!(
            ".{}.{}.{}.tmp",
            file_name,
            std::process::id(),
            Ulid::generate()
        ));
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if permissions.is_some() {
            options.mode(0o600);
        }
        match options.open(&candidate).await {
            Ok(file) => {
                temporary = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(Error::io(error)),
        }
    }

    let (temporary_path, mut file) = temporary.ok_or_else(|| {
        Error::Other(format!(
            "Failed to allocate a temporary file for {}",
            path.display()
        ))
    })?;

    let write_result = async {
        file.write_all(content).await.map_err(Error::io)?;
        file.flush().await.map_err(Error::io)?;
        file.sync_all().await.map_err(Error::io)?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions).await.map_err(Error::io)?;
        }
        drop(file);
        tokio::fs::rename(&temporary_path, path)
            .await
            .map_err(Error::io)?;
        #[cfg(unix)]
        match tokio::fs::File::open(parent).await {
            Ok(dir) => {
                if let Err(error) = dir.sync_all().await {
                    warn!(
                        dir = %parent.display(),
                        error = %error,
                        "Failed to sync parent directory after atomic rename"
                    );
                }
            }
            Err(error) => {
                warn!(
                    dir = %parent.display(),
                    error = %error,
                    "Failed to open parent directory to sync after atomic rename"
                );
            }
        }
        Ok::<(), Error>(())
    }
    .await;

    if write_result.is_err() {
        let _ = tokio::fs::remove_file(&temporary_path).await;
    }
    write_result
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum JsonPathSegment {
    Key(String),
    Index(usize),
}

/// Parse the dot/bracket mutation path used by `json_set`:
/// `$.a.b`, `a.b`, `$.items[0].name`, `$['key.with.dots']`.
fn parse_json_path(path: &str) -> std::result::Result<Vec<JsonPathSegment>, String> {
    let mut chars = path.chars().peekable();
    if chars.peek() == Some(&'$') {
        chars.next();
    }

    let mut segments = Vec::new();
    while let Some(ch) = chars.next() {
        match ch {
            '.' => {
                let mut key = String::new();
                while let Some(next) = chars.peek().copied() {
                    if next == '.' || next == '[' {
                        break;
                    }
                    key.push(next);
                    chars.next();
                }
                if key.is_empty() {
                    return Err(format!("empty object key in path `{path}`"));
                }
                segments.push(JsonPathSegment::Key(key));
            }
            '[' => {
                while chars.peek().is_some_and(|ch| ch.is_whitespace()) {
                    chars.next();
                }
                match chars.peek().copied() {
                    Some(quote @ ('\'' | '"')) => {
                        chars.next();
                        let mut key = String::new();
                        let mut escaped = false;
                        let mut closed = false;
                        for next in chars.by_ref() {
                            if escaped {
                                key.push(next);
                                escaped = false;
                            } else if next == '\\' {
                                escaped = true;
                            } else if next == quote {
                                closed = true;
                                break;
                            } else {
                                key.push(next);
                            }
                        }
                        if !closed || chars.next() != Some(']') {
                            return Err(format!("unterminated quoted key in path `{path}`"));
                        }
                        segments.push(JsonPathSegment::Key(key));
                    }
                    Some(_) => {
                        let mut index = String::new();
                        let mut closed = false;
                        for next in chars.by_ref() {
                            if next == ']' {
                                closed = true;
                                break;
                            }
                            index.push(next);
                        }
                        if !closed {
                            return Err(format!("unclosed bracket in path `{path}`"));
                        }
                        let index = index.trim().parse::<usize>().map_err(|_| {
                            format!("array index must be a non-negative integer in `{path}`")
                        })?;
                        segments.push(JsonPathSegment::Index(index));
                    }
                    None => return Err(format!("unclosed bracket in path `{path}`")),
                }
            }
            other if segments.is_empty() => {
                let mut key = String::from(other);
                while let Some(next) = chars.peek().copied() {
                    if next == '.' || next == '[' {
                        break;
                    }
                    key.push(next);
                    chars.next();
                }
                segments.push(JsonPathSegment::Key(key));
            }
            _ => return Err(format!("unexpected character in path `{path}`")),
        }
    }

    Ok(segments)
}

fn set_json_path(
    root: &mut serde_json::Value,
    segments: &[JsonPathSegment],
    value: serde_json::Value,
) -> std::result::Result<(), String> {
    if segments.is_empty() {
        *root = value;
        return Ok(());
    }

    let mut current = root;
    for (position, segment) in segments.iter().enumerate() {
        let last = position + 1 == segments.len();
        let next_is_index = matches!(segments.get(position + 1), Some(JsonPathSegment::Index(_)));

        match segment {
            JsonPathSegment::Key(key) => {
                if current.is_null() {
                    *current = serde_json::json!({});
                }
                let object = current
                    .as_object_mut()
                    .ok_or_else(|| format!("path parent `{key}` is not an object"))?;
                if last {
                    object.insert(key.clone(), value);
                    return Ok(());
                }
                current = object.entry(key.clone()).or_insert_with(|| {
                    if next_is_index {
                        serde_json::json!([])
                    } else {
                        serde_json::json!({})
                    }
                });
            }
            JsonPathSegment::Index(index) => {
                if current.is_null() {
                    *current = serde_json::json!([]);
                }
                let array = current
                    .as_array_mut()
                    .ok_or_else(|| format!("path parent at index {index} is not an array"))?;
                if array.len() <= *index {
                    array.resize(index + 1, serde_json::Value::Null);
                }
                if last {
                    array[*index] = value;
                    return Ok(());
                }
                if array[*index].is_null() {
                    array[*index] = if next_is_index {
                        serde_json::json!([])
                    } else {
                        serde_json::json!({})
                    };
                }
                current = &mut array[*index];
            }
        }
    }

    Ok(())
}

impl FileTools {
    /// Create new file tools with a working directory and default config
    pub fn new(working_dir: impl AsRef<Path>) -> Self {
        Self::with_config(working_dir, FileToolsConfig::default())
    }

    /// Create new file tools with custom configuration
    pub fn with_config(working_dir: impl AsRef<Path>, config: FileToolsConfig) -> Self {
        Self::with_resolver(RootResolver::single(working_dir), config)
    }

    /// Create file tools with multiple named roots.
    pub fn with_roots(
        roots: Vec<NamedRoot>,
        default_root: Option<String>,
        config: FileToolsConfig,
    ) -> Result<Self> {
        Ok(Self::with_resolver(
            RootResolver::new(roots, default_root)?,
            config,
        ))
    }

    /// Create file tools around an existing root resolver.
    pub fn with_resolver(roots: RootResolver, mut config: FileToolsConfig) -> Self {
        if roots.access().is_some() {
            config.allow_runtime_roots = false;
        }
        if roots.read_only() {
            return Self::from_parts(roots, config, None, SnapshotStoreStatus::Disabled);
        }
        let (snapshot_store, status) = match crate::storage::open(&roots, &config) {
            Ok((store, path)) => {
                info!(path = %path.display(), "Initialized persistent snapshot store");
                (Some(store), SnapshotStoreStatus::Persistent(path))
            }
            Err(e) => {
                warn!(
                    "Failed to initialize persistent snapshot store: {}. Using in-memory fallback.",
                    e
                );
                (None, SnapshotStoreStatus::InMemory(e.to_string()))
            }
        };

        Self::from_parts(roots, config, snapshot_store, status)
    }

    /// Create an in-memory tool set that never creates `.turboedit` or opens a
    /// database. Useful for schema introspection and embedders that only need
    /// the registered tool catalog.
    pub fn ephemeral(working_dir: impl AsRef<Path>) -> Self {
        Self::from_parts(
            RootResolver::single(working_dir),
            FileToolsConfig::default(),
            None,
            SnapshotStoreStatus::InMemory("ephemeral tool instance".into()),
        )
    }

    /// Create a schema-only tool set with multiple named roots.
    pub fn ephemeral_with_roots(
        roots: Vec<NamedRoot>,
        default_root: Option<String>,
    ) -> Result<Self> {
        Ok(Self::from_parts(
            RootResolver::new(roots, default_root)?,
            FileToolsConfig::default(),
            None,
            SnapshotStoreStatus::InMemory("ephemeral tool instance".into()),
        ))
    }

    /// Create a schema-only tool set from an existing root resolver.
    pub fn ephemeral_with_resolver(roots: RootResolver) -> Self {
        Self::from_parts(
            roots,
            FileToolsConfig::default(),
            None,
            SnapshotStoreStatus::InMemory("ephemeral tool instance".into()),
        )
    }

    fn from_parts(
        roots: RootResolver,
        config: FileToolsConfig,
        snapshot_store: Option<SnapshotStore>,
        status: SnapshotStoreStatus,
    ) -> Self {
        // Create rate limiter
        let quota = Quota::per_second(
            NonZeroU32::new(config.rate_limit_per_second).unwrap_or(NonZeroU32::new(100).unwrap()),
        );
        let rate_limiter = Arc::new(RateLimiter::direct(quota));

        Self {
            roots,
            config,
            histories: Arc::new(RwLock::new(HashMap::new())),
            content_versions: Arc::new(RwLock::new(HashMap::new())),
            snapshot_store: Arc::new(RwLock::new(snapshot_store)),
            snapshot_store_status: Arc::new(RwLock::new(status)),
            edit_engine: EditEngine::new(),
            rate_limiter,
            request_cache: Arc::new(DashMap::new()),
            snapshot_counter: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            expiration_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Create file tools with current directory as working dir
    pub fn with_cwd() -> Result<Self> {
        let cwd = std::env::current_dir().map_err(Error::io)?;
        Ok(Self::new(cwd))
    }

    /// Get the default working directory.
    pub fn working_dir(&self) -> &Path {
        self.roots.default_path()
    }

    /// Get working directory as a string for display/serialization
    pub fn working_dir_string(&self) -> String {
        self.roots.default_path().display().to_string()
    }

    /// Get the shared root resolver for command/git integrations.
    pub fn root_resolver(&self) -> &RootResolver {
        &self.roots
    }

    /// List configured roots, default first.
    pub fn roots(&self) -> Vec<RootInfo> {
        self.roots.list()
    }

    /// Add a named root. The caller is responsible for enforcing runtime
    /// authorization policy.
    pub fn add_root(&self, name: String, path: impl AsRef<Path>) -> Result<RootInfo> {
        self.roots.add(name, path)
    }

    /// Add a root whose canonical path was explicitly approved.
    pub(crate) fn add_approved_root(&self, name: String, path: &Path) -> Result<RootInfo> {
        self.roots.add_approved(name, path)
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
        Ulid::generate().to_string()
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
        let resolved = self.roots.default_path();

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

        let can_write = !self.roots.read_only() && {
            use std::io::Write;

            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default();
            let temp_file = resolved.join(format!(
                ".turboedit_write_test-{}-{nonce}",
                std::process::id()
            ));
            let open_result = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_file);
            match open_result {
                Ok(mut file) => {
                    let result = file.write_all(b"test");
                    drop(file);
                    let _ = std::fs::remove_file(&temp_file);
                    result.is_ok()
                }
                Err(_) => false,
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

        let roots = self.roots.list();
        Ok(WorkingDirInfo {
            path: resolved.display().to_string(),
            root: self.roots.default_root_name().to_string(),
            roots,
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

    /// Resolve a path inside its selected root.
    ///
    /// Security considerations:
    /// - Lexically normalizes `..` before checking containment.
    /// - Canonicalizes the existing path or nearest existing ancestor, so
    ///   symlink chains cannot escape the workspace.
    /// - Rejects broken symlinks instead of letting a later write follow them.
    /// - Returns the canonical target for existing paths; for new paths, it
    ///   appends the missing suffix to the canonical parent.
    fn resolve_target(&self, path: &str) -> Result<ResolvedRootPath> {
        self.roots.resolve(path)
    }

    fn resolve_path(&self, path: &str) -> Result<PathBuf> {
        Ok(self.resolve_target(path)?.path)
    }

    /// Stable key for snapshots/history. Default-root files retain the
    /// historical relative key; other roots are root-qualified.
    fn storage_key(&self, path: &str) -> Result<String> {
        Ok(self.resolve_target(path)?.qualified_path())
    }

    /// Resolve a directory entry without following the final component.
    ///
    /// This is required for operations such as delete and rename: unlinking or
    /// renaming a symlink must affect the link itself, not its target. Parent
    /// directories are still canonicalized and confined to the workspace.
    fn resolve_entry_path(&self, path: &str) -> Result<PathBuf> {
        Ok(self.roots.resolve_entry(path)?.path)
    }

    pub(crate) fn check_write_size(&self, size: usize) -> Result<()> {
        if size as u64 > self.config.max_file_size {
            return Err(Error::InvalidInput {
                message: format!(
                    "Output size {size} bytes exceeds maximum allowed {} bytes",
                    self.config.max_file_size
                ),
            });
        }
        Ok(())
    }

    /// Check file size against limit
    async fn check_file_size(&self, path: &Path) -> Result<u64> {
        let metadata = tokio::fs::metadata(path).await.map_err(Error::io)?;
        if !metadata.is_file() {
            return Err(Error::InvalidInput {
                message: format!("Expected a regular file: {}", path.display()),
            });
        }
        let size = metadata.len();
        if size > self.config.max_file_size {
            return Err(Error::Other(format!(
                "File size {} bytes exceeds maximum allowed {} bytes. Use read_lines, head, or tail for partial reads instead of reading the whole file.",
                size, self.config.max_file_size
            )));
        }
        Ok(size)
    }

    /// Read file contents with rate limiting and size checks
    #[instrument(skip(self), fields(path = %path))]
    pub async fn read_file(&self, path: &str) -> Result<String> {
        self.check_rate_limit().await?;
        self.read_file_unchecked(path).await
    }

    async fn read_file_unchecked(&self, path: &str) -> Result<String> {
        let guard = get_metrics().map(|m| m.operation_start("read_file"));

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
        self.roots.require_write()?;
        self.check_rate_limit().await?;
        self.write_file_unchecked(path, content).await
    }

    async fn write_file_unchecked(&self, path: &str, content: &str) -> Result<()> {
        self.roots.require_write()?;
        let guard = get_metrics().map(|m| m.operation_start("write_file"));
        self.check_write_size(content.len())?;
        let content_len = content.len() as u64;

        let resolved = self.resolve_path(path)?;

        if let Some(parent) = resolved.parent()
            && let Err(e) = tokio::fs::create_dir_all(parent).await
        {
            if let Some(g) = guard {
                g.failure("dir_create_error");
            }
            return Err(Error::io(e));
        }

        let previous = if tokio::fs::try_exists(&resolved).await.map_err(Error::io)? {
            self.check_file_size(&resolved).await?;
            Some(
                tokio::fs::read_to_string(&resolved)
                    .await
                    .map_err(Error::io)?,
            )
        } else {
            None
        };
        let write_result = atomic_write(&resolved, content.as_bytes()).await;

        match write_result {
            Ok(()) => {
                self.index_mutation_versions(path, previous.as_deref(), content, "write_file")
                    .await;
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
        if !dry_run {
            self.roots.require_write()?;
        }
        self.check_rate_limit().await?;
        self.edit_file_unchecked(path, edits, expected_hash, dry_run)
            .await
    }

    async fn edit_file_unchecked(
        &self,
        path: &str,
        edits: &str,
        expected_hash: Option<&str>,
        dry_run: bool,
    ) -> Result<EditResult> {
        if !dry_run {
            self.roots.require_write()?;
        }
        let guard = get_metrics().map(|m| m.operation_start("edit_file"));

        let resolved = self.resolve_path(path)?;
        self.check_file_size(&resolved).await?;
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
                edit_engine.apply_edits_with_content(&content_clone, &blocks_clone, dry_run)
            }),
        )
        .await;

        let (result, new_content) = match edit_result {
            Ok(Ok(Ok(result))) => result,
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
                    "Edit operation exceeded the {}ms caller timeout",
                    self.config.edit_timeout_ms
                )));
            }
        };

        // Record edit metrics
        if let Some(metrics) = get_metrics() {
            let exact_count = result
                .match_strategies
                .iter()
                .filter(|strategy| matches!(strategy, turboedit_core::MatchStrategy::Exact))
                .count() as u64;
            let fallback_count = (result.match_strategies.len() as u64).saturating_sub(exact_count);
            metrics.record_edit(blocks.len() as u64, fallback_count, exact_count);
        }

        self.check_write_size(new_content.len())?;
        if !dry_run && result.success {
            let write_result = atomic_write(&resolved, new_content.as_bytes()).await;

            if let Err(e) = write_result {
                if let Some(g) = guard {
                    g.failure("write_error");
                }
                return Err(e);
            }
            self.index_mutation_versions(path, Some(&current_content), &new_content, "edit_file")
                .await;

            if let Some(metrics) = get_metrics() {
                metrics.record_file_io("edit_file", new_content.len() as u64, true);
            }
        }

        if let Some(g) = guard {
            g.success();
        }
        Ok(result)
    }

    /// Insert text before a 1-indexed line, preserving the file's line endings.
    #[instrument(skip(self, content), fields(path = %path, line = line))]
    pub async fn insert_lines(
        &self,
        path: &str,
        line: usize,
        content: &str,
        expected_hash: Option<&str>,
        dry_run: bool,
    ) -> Result<EditResult> {
        if !dry_run {
            self.roots.require_write()?;
        }
        self.check_rate_limit().await?;
        self.insert_lines_unchecked(path, line, content, expected_hash, dry_run)
            .await
    }

    async fn insert_lines_unchecked(
        &self,
        path: &str,
        line: usize,
        content: &str,
        expected_hash: Option<&str>,
        dry_run: bool,
    ) -> Result<EditResult> {
        if !dry_run {
            self.roots.require_write()?;
        }
        let guard = get_metrics().map(|m| m.operation_start("insert_lines"));

        let resolved = self.resolve_path(path)?;
        self.check_file_size(&resolved).await?;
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

        let new_content = match self
            .edit_engine
            .insert_at_line(&current_content, line, content)
        {
            Ok(content) => content,
            Err(e) => {
                if let Some(g) = guard {
                    g.failure("invalid_line");
                }
                return Err(e);
            }
        };

        self.check_write_size(new_content.len())?;
        let diff_preview = if dry_run {
            Some(diffy::create_patch(&current_content, &new_content).to_string())
        } else {
            None
        };

        if !dry_run {
            if let Err(e) = atomic_write(&resolved, new_content.as_bytes()).await {
                if let Some(g) = guard {
                    g.failure("write_error");
                }
                return Err(e);
            }
            self.index_mutation_versions(
                path,
                Some(&current_content),
                &new_content,
                "insert_lines",
            )
            .await;
            if let Some(metrics) = get_metrics() {
                metrics.record_file_io("insert_lines", new_content.len() as u64, true);
            }
        }

        if let Some(g) = guard {
            g.success();
        }

        Ok(EditResult {
            success: true,
            old_hash: compute_hash(&current_content),
            new_hash: compute_hash(&new_content),
            blocks_applied: 1,
            total_blocks: 1,
            diff_preview,
            warnings: Vec::new(),
            match_strategies: Vec::new(),
        })
    }

    /// Delete file (idempotent - succeeds if file doesn't exist)
    #[instrument(skip(self), fields(path = %path))]
    pub async fn delete_file(&self, path: &str) -> Result<DeleteResult> {
        self.roots.require_write()?;
        self.check_rate_limit().await?;
        self.delete_file_unchecked(path).await
    }

    async fn delete_file_unchecked(&self, path: &str) -> Result<DeleteResult> {
        self.roots.require_write()?;
        let resolved = self.resolve_entry_path(path)?;

        match tokio::fs::symlink_metadata(&resolved).await {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Idempotent: return success with already_deleted flag.
                return Ok(DeleteResult {
                    path: path.to_string(),
                    deleted: false,
                    already_deleted: true,
                });
            }
            Err(error) => return Err(Error::io(error)),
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
        self.roots.require_write()?;
        self.check_rate_limit().await?;
        let from_path = self.resolve_entry_path(from)?;
        let to_path = self.resolve_entry_path(to)?;

        if tokio::fs::symlink_metadata(&from_path).await.is_err() {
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
        self.roots.require_write()?;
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
        self.roots.require_write()?;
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
        self.roots.require_write()?;
        self.check_rate_limit().await?;
        self.snapshot_unchecked(path, message).await
    }

    async fn snapshot_unchecked(&self, path: &str, message: Option<String>) -> Result<String> {
        self.roots.require_write()?;
        let guard = get_metrics().map(|m| m.operation_start("snapshot"));

        let content = self.read_file_unchecked(path).await?;
        let content_size = content.len() as u64;
        let storage_key = self.storage_key(path)?;

        // Try persistent storage first (async to avoid blocking)
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            let result = store
                .save_snapshot_async(storage_key.clone(), content.clone(), message.clone())
                .await;
            if result.is_ok() {
                if let Some(metrics) = get_metrics() {
                    metrics.record_snapshot_created(content_size);
                }
                if let Some(g) = guard {
                    g.success();
                }

                self.schedule_expiration();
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
        let history = histories.entry(storage_key).or_default();
        let hash = history.snapshot(&content, message);

        if let Some(metrics) = get_metrics() {
            metrics.record_snapshot_created(content_size);
        }
        if let Some(g) = guard {
            g.success();
        }
        Ok(hash)
    }

    fn schedule_expiration(&self) {
        use std::sync::atomic::Ordering;
        if self.snapshot_counter.fetch_add(1, Ordering::Relaxed) % 100 != 99
            || self.expiration_running.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let tools = self.clone();
        tokio::spawn(async move {
            let result = tools.run_snapshot_expiration().await;
            tools.expiration_running.store(false, Ordering::Release);
            if let Err(error) = result {
                warn!("Snapshot expiration failed: {error}");
            }
        });
    }

    /// Best-effort persistence for content hashes returned by mutating
    /// tools. Keeping both sides of a mutation makes old_hash and new_hash
    /// resolvable by diff_versions/merge_file/rollback.
    async fn index_mutation_versions(
        &self,
        path: &str,
        previous: Option<&str>,
        new_content: &str,
        operation: &str,
    ) {
        if let Some(previous) = previous {
            self.save_content_version(path, previous, operation).await;
        }
        self.save_content_version(path, new_content, operation)
            .await;
    }

    async fn save_content_version(&self, path: &str, content: &str, operation: &str) {
        let storage_key = match self.storage_key(path) {
            Ok(key) => key,
            Err(error) => {
                warn!(
                    "Could not resolve content-version key for {}: {}",
                    path, error
                );
                return;
            }
        };
        let hash = compute_hash(content);
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            if let Err(error) = store
                .save_content_version_async(storage_key, hash.clone(), content.to_string())
                .await
            {
                warn!("Could not save content version for {}: {}", path, error);
            } else {
                self.schedule_expiration();
            }
        } else if let Ok(mut versions) = self.content_versions.write() {
            versions
                .entry(storage_key)
                .or_default()
                .insert(hash.clone(), content.to_string());
        }

        debug!(
            "Indexed {} content version {} for {}",
            operation, hash, path
        );
    }

    /// Rollback file to a previous snapshot
    #[instrument(skip(self), fields(path = %path, hash = %hash))]
    pub async fn rollback(&self, path: &str, hash: &str) -> Result<()> {
        self.roots.require_write()?;
        self.check_rate_limit().await?;
        self.rollback_unchecked(path, hash).await
    }

    async fn rollback_unchecked(&self, path: &str, hash: &str) -> Result<()> {
        self.roots.require_write()?;
        let guard = get_metrics().map(|m| m.operation_start("rollback"));

        let content = match self.load_snapshot_content(path, hash).await {
            Ok(content) => content,
            Err(e) => {
                if let Some(g) = guard {
                    g.failure("snapshot_not_found");
                }
                return Err(e);
            }
        };

        let result = self.write_file_unchecked(path, &content).await;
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

    /// Load snapshot content from the active store without hiding database
    /// failures behind the in-memory fallback.
    async fn load_snapshot_content(&self, path: &str, hash: &str) -> Result<String> {
        let storage_key = self.storage_key(path)?;
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            match store
                .get_snapshot_async(storage_key.clone(), hash.to_string())
                .await
            {
                Ok(content) => return Ok(content),
                Err(Error::SnapshotNotFound(_)) => {}
                Err(error) => return Err(error),
            }
            match store
                .get_content_version_async(storage_key.clone(), hash.to_string())
                .await
            {
                Ok(content) => return Ok(content),
                Err(Error::SnapshotNotFound(_)) => {}
                Err(error) => return Err(error),
            }
        } else {
            let histories = self
                .histories
                .read()
                .map_err(|e| Error::Other(format!("Lock poisoned: {}", e)))?;
            if let Some(content) = histories
                .get(&storage_key)
                .and_then(|history| history.rollback_to(hash).ok())
            {
                return Ok(content);
            }
            let versions = self
                .content_versions
                .read()
                .map_err(|e| Error::Other(format!("Lock poisoned: {}", e)))?;
            if let Some(content) = versions
                .get(&storage_key)
                .and_then(|versions| versions.get(hash))
            {
                return Ok(content.clone());
            }
        }

        // Mutation responses expose content hashes. Accept the current
        // file's hash even when snapshot persistence was best-effort or the
        // file was changed outside TurboEdit.
        if let Ok(current) = self.read_file(path).await
            && compute_hash(&current) == hash
        {
            return Ok(current);
        }

        Err(Error::SnapshotNotFound(hash.to_string()))
    }

    /// List all snapshots for a file
    pub async fn list_snapshots(&self, path: &str) -> Result<Vec<SnapshotInfo>> {
        let storage_key = self.storage_key(path)?;
        // Try persistent storage first (async to avoid blocking)
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            return store.list_snapshots_async(storage_key.clone()).await;
        }

        // Fall back to in-memory storage
        let histories = self
            .histories
            .read()
            .map_err(|e| Error::Other(format!("Lock poisoned: {}", e)))?;
        let history = histories
            .get(&storage_key)
            .ok_or_else(|| Error::Other(format!("No history found for file: {}", path)))?;
        Ok(history.list_snapshots())
    }

    /// Clear history for a specific file
    pub async fn clear_history(&self, path: &str) -> Result<()> {
        self.roots.require_write()?;
        let storage_key = self.storage_key(path)?;
        // Clear from persistent storage (async to avoid blocking)
        let store_opt = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(store) = store_opt {
            store.clear_snapshots_async(storage_key.clone()).await?;
            store
                .clear_content_versions_async(storage_key.clone())
                .await?;
        }

        // Clear from in-memory storage
        if let Ok(mut histories) = self.histories.write() {
            histories.remove(&storage_key);
        }
        if let Ok(mut versions) = self.content_versions.write() {
            versions.remove(&storage_key);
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

        self.check_rate_limit().await?;
        let mut results = Vec::with_capacity(paths.len());

        for path in paths {
            let result = match self.read_file_unchecked(&path).await {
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

    /// Perform multiple edit/insert/write/delete operations in a batch
    pub async fn batch_edit(&self, operations: Vec<BatchEditOp>) -> Result<BatchEditResponse> {
        if operations.iter().any(|op| {
            !matches!(
                op,
                BatchEditOp::Edit { dry_run: true, .. }
                    | BatchEditOp::InsertLines { dry_run: true, .. }
            )
        }) {
            self.roots.require_write()?;
        }
        if operations.len() > self.config.max_batch_files {
            return Err(Error::Other(format!(
                "Batch size {} exceeds maximum {}",
                operations.len(),
                self.config.max_batch_files
            )));
        }

        self.check_rate_limit().await?;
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
                        .edit_file_unchecked(&path, &edits, expected_hash.as_deref(), dry_run)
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
                BatchEditOp::InsertLines {
                    path,
                    line,
                    content,
                    expected_hash,
                    dry_run,
                } => match self
                    .insert_lines_unchecked(
                        &path,
                        line,
                        &content,
                        expected_hash.as_deref(),
                        dry_run,
                    )
                    .await
                {
                    Ok(edit_result) => BatchEditResult {
                        operation_index: idx,
                        success: true,
                        path: path.clone(),
                        operation_type: "insert_lines".to_string(),
                        error: None,
                        edit_result: Some(edit_result),
                    },
                    Err(e) => BatchEditResult {
                        operation_index: idx,
                        success: false,
                        path: path.clone(),
                        operation_type: "insert_lines".to_string(),
                        error: Some(e.to_string()),
                        edit_result: None,
                    },
                },
                BatchEditOp::Write { path, content } => {
                    match self.write_file_unchecked(&path, &content).await {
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
                BatchEditOp::Delete { path } => match self.delete_file_unchecked(&path).await {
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
        self.roots.require_write()?;
        let guard = get_metrics().map(|m| m.operation_start("merge_file"));

        let base_content = match self.load_snapshot_content(path, base_hash).await {
            Ok(content) => content,
            Err(e) => {
                if let Some(g) = guard {
                    g.failure("base_not_found");
                }
                return Err(e);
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
        if pattern.is_empty() {
            return Ok(Vec::new());
        }

        let content = self.read_file(path).await?;
        Ok(find_matches_in_content(&content, pattern))
    }

    /// Search for pattern across multiple files in a directory
    pub async fn find_in_files(
        &self,
        pattern: &str,
        directory: &str,
        glob_pattern: Option<String>,
        max_depth: Option<usize>,
    ) -> Result<Vec<FileSearchResult>> {
        if pattern.is_empty() {
            return Ok(Vec::new());
        }

        let max_depth = max_depth.unwrap_or(5).min(self.config.max_depth);
        let mut results = Vec::new();

        let resolved_target = self.resolve_target(directory)?;
        let resolved_dir = resolved_target.path.clone();
        if !resolved_dir.is_dir() {
            return Err(Error::Other(format!(
                "{:?} is not a directory",
                resolved_dir
            )));
        }

        let matcher = if let Some(ref pat) = glob_pattern {
            Some(
                Glob::new(pat)
                    .map_err(|e| Error::Other(format!("Invalid glob pattern: {}", e)))?
                    .compile_matcher(),
            )
        } else {
            None
        };

        let mut builder = WalkBuilder::new(&resolved_dir);
        builder
            .hidden(true)
            .git_ignore(true)
            .git_exclude(true)
            .max_depth(Some(max_depth));

        for entry in builder.build() {
            let Ok(entry) = entry else {
                continue;
            };
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }

            let full_path = entry.path();
            let relative_to_search_root =
                full_path.strip_prefix(&resolved_dir).unwrap_or(full_path);
            if let Some(ref matcher) = matcher
                && !matcher.is_match(relative_to_search_root)
            {
                continue;
            }

            let relative_path = match full_path.strip_prefix(&resolved_target.root_path) {
                Ok(path) => path.display().to_string(),
                Err(_) => continue,
            };
            let relative_path = self
                .roots
                .qualify(&resolved_target.root_name, Path::new(&relative_path))?;

            if self.check_file_size(full_path).await.is_err() {
                continue;
            }

            match tokio::fs::read_to_string(full_path).await {
                Ok(content) => {
                    let matches = find_matches_in_content(&content, pattern);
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

        results.sort_by(|a, b| a.path.cmp(&b.path));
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
        self.roots.require_write()?;
        let old_content = self.read_file(path).await?;
        let old_hash = compute_hash(&old_content);

        let new_content = self.edit_engine.apply_patch(&old_content, patch)?;
        let new_hash = compute_hash(&new_content);

        self.write_file(path, &new_content).await?;

        let rendered = diffy::create_patch(&old_content, &new_content);
        let mut lines_added = 0;
        let mut lines_removed = 0;
        for hunk in rendered.hunks() {
            for line in hunk.lines() {
                match line {
                    diffy::Line::Insert(_) => lines_added += 1,
                    diffy::Line::Delete(_) => lines_removed += 1,
                    diffy::Line::Context(_) => {}
                }
            }
        }

        Ok(ApplyPatchResult {
            success: true,
            old_hash,
            new_hash,
            lines_added,
            lines_removed,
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
        let content1 = self.load_snapshot_content(path, hash1).await?;
        let content2 = self.load_snapshot_content(path, hash2).await?;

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
                let Ok(metadata) = tokio::fs::symlink_metadata(&entry_path).await else {
                    continue;
                };
                let Some(relative_path) = entry_path.to_str() else {
                    continue;
                };

                // Do not follow symlinks while recursing so internal directory
                // cycles cannot loop and entries stay bounded to the root.
                if metadata.file_type().is_symlink() {
                    let Ok(target) = self.resolve_path(relative_path) else {
                        continue;
                    };
                    let Some(entry_name) = entry_path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    let is_dir = target.is_dir();
                    children.push(TreeNode {
                        name: entry_name.to_string(),
                        is_file: !is_dir,
                        children: if is_dir { Some(vec![]) } else { None },
                    });
                    continue;
                }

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
        self.git_status_for_root(None).await
    }

    /// Get git status for a selected root.
    pub async fn git_status_for_root(&self, root: Option<&str>) -> Result<GitStatusInfo> {
        // Status can consult repository-defined filters.
        self.roots.require_processes()?;
        let root_path = match root {
            Some(selector) => self.roots.resolve_root_selector(selector)?.path,
            None => self.roots.default_path().to_path_buf(),
        };
        // Try to discover the repository
        let repo = match gix::discover(&root_path) {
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

        use gix::diff::index::Change;
        use gix::status::{Item, index_worktree::iter::Summary};
        let mut modified = Vec::new();
        let mut added = Vec::new();
        let mut deleted = Vec::new();
        let mut untracked = Vec::new();
        let status = repo
            .status(gix::progress::Discard)
            .and_then(|platform| platform.into_iter(Vec::new()))
            .map_err(|e| Error::Other(format!("Cannot read Git status: {e}")))?;
        for item in status {
            let item =
                item.map_err(|e| Error::Other(format!("Cannot read Git status entry: {e}")))?;
            let path = item.location().to_string();
            match item {
                Item::TreeIndex(Change::Addition { .. }) => added.push(path),
                Item::TreeIndex(Change::Deletion { .. }) => deleted.push(path),
                Item::TreeIndex(_) => modified.push(path),
                Item::IndexWorktree(change) => match change.summary() {
                    Some(Summary::Added) => untracked.push(path),
                    Some(Summary::Removed) => deleted.push(path),
                    Some(Summary::IntentToAdd) => added.push(path),
                    Some(_) => modified.push(path),
                    None => {}
                },
            }
        }
        added.sort();
        added.dedup();
        modified.sort();
        modified.dedup();
        deleted.sort();
        deleted.dedup();
        untracked.sort();
        untracked.dedup();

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
        self.roots.require_write()?;
        let store = self
            .snapshot_store
            .read()
            .ok()
            .and_then(|guard| guard.clone())
            .ok_or_else(|| Error::Other("Persistent snapshot storage not available".to_string()))?;

        let files = if let Some(patterns) = filters {
            let mut all_files = Vec::new();
            for root in self.roots.list() {
                for pattern in &patterns {
                    all_files.extend(
                        self.list_files_recursive_for_root(
                            Some(&root.name),
                            Some(pattern.clone()),
                            None,
                        )
                        .await?,
                    );
                }
            }
            all_files.sort();
            all_files.dedup();
            all_files
        } else {
            let mut all_files = Vec::new();
            for root in self.roots.list() {
                all_files.extend(
                    self.list_files_recursive_for_root(Some(&root.name), None, None)
                        .await?,
                );
            }
            all_files.sort();
            all_files.dedup();
            all_files
        };

        if files.len() > self.config.max_batch_files {
            return Err(Error::Other(format!(
                "Workspace snapshot would include {} files, exceeding maximum {}",
                files.len(),
                self.config.max_batch_files
            )));
        }

        self.check_rate_limit().await?;
        let mut file_hashes = Vec::new();

        for file_path in &files {
            let hash = self
                .snapshot_unchecked(file_path, Some(message.clone()))
                .await?;
            file_hashes.push((file_path.clone(), hash));
        }

        // Serialize the complete path/hash pairs so paths containing
        // separators cannot make two different manifests hash identically.
        let composite_data = serde_json::to_string(&file_hashes)
            .map_err(|e| Error::Other(format!("Failed to serialize workspace manifest: {e}")))?;
        let workspace_hash = compute_hash(&composite_data);

        store
            .save_workspace_snapshot_async(
                workspace_hash.clone(),
                message.clone(),
                file_hashes.clone(),
            )
            .await?;

        let timestamp = jiff::Timestamp::now().to_string();
        let snapshot_files: Vec<String> = file_hashes
            .into_iter()
            .map(|(file_path, _)| file_path)
            .collect();

        Ok(WorkspaceSnapshot {
            hash: workspace_hash,
            timestamp,
            message,
            file_count: snapshot_files.len(),
            files: snapshot_files,
        })
    }

    /// Restore a workspace snapshot
    pub async fn restore_workspace_snapshot(
        &self,
        workspace_hash: String,
    ) -> Result<serde_json::Value> {
        self.roots.require_write()?;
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

        self.check_rate_limit().await?;
        let mut restored = Vec::new();
        let mut errors = Vec::new();

        for (file_path, file_hash) in files {
            match self.rollback_unchecked(&file_path, &file_hash).await {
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

        let store = store_opt
            .ok_or_else(|| Error::Other("Persistent snapshot storage not available".to_string()))?;
        let metas = store.list_workspace_snapshots_async().await?;
        Ok(metas
            .into_iter()
            .map(|m| WorkspaceSnapshot {
                hash: m.hash,
                timestamp: jiff::Timestamp::from_second(m.timestamp)
                    .map(|timestamp| timestamp.to_string())
                    .unwrap_or_default(),
                message: m.message,
                file_count: m.file_count as usize,
                files: Vec::new(), // Not loading full file list for performance
            })
            .collect())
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
        self.list_files_recursive_for_root(None, pattern, options)
            .await
    }

    /// List files recursively under one root selector.
    pub async fn list_files_recursive_for_root(
        &self,
        root: Option<&str>,
        pattern: Option<String>,
        options: Option<ListFilesOptions>,
    ) -> Result<Vec<String>> {
        let opts = options.unwrap_or_default();
        let max_depth = opts.max_depth.unwrap_or(10).min(self.config.max_depth);
        let target = match root {
            Some(selector) => self.roots.resolve_root_selector(selector)?,
            None => self
                .roots
                .resolve_named_root(self.roots.default_root_name())?,
        };
        let root_name = target.root_name;
        let root_path = target.root_path;
        let base_path = target.path;
        let matcher = pattern
            .as_deref()
            .map(|pattern| {
                Glob::new(pattern)
                    .map(|glob| glob.compile_matcher())
                    .map_err(|e| Error::Other(format!("Invalid glob pattern: {e}")))
            })
            .transpose()?;

        if matches!((opts.min_size_bytes, opts.max_size_bytes), (Some(min), Some(max)) if min > max)
        {
            return Err(Error::Other("min_size_bytes exceeds max_size_bytes".into()));
        }
        let mut excludes = globset::GlobSetBuilder::new();
        for glob in &opts.exclude {
            excludes.add(
                Glob::new(glob)
                    .map_err(|e| Error::Other(format!("Invalid exclusion glob: {e}")))?,
            );
        }
        let excludes = excludes.build().map_err(|e| Error::Other(e.to_string()))?;
        let mut files = Vec::new();
        let mut collect = |path: &std::path::Path| -> Result<()> {
            let relative = path.strip_prefix(&base_path).unwrap_or(path);
            if matcher.as_ref().is_some_and(|m| !m.is_match(relative))
                || excludes.is_match(relative)
                || opts.file_types.as_ref().is_some_and(|types| {
                    !path
                        .extension()
                        .is_some_and(|ext| types.iter().any(|t| ext == t.as_str()))
                })
            {
                return Ok(());
            }
            if opts.min_size_bytes.is_some() || opts.max_size_bytes.is_some() {
                let Ok(metadata) = path.symlink_metadata() else {
                    return Ok(());
                };
                if !metadata.is_file()
                    || opts.min_size_bytes.is_some_and(|min| metadata.len() < min)
                    || opts.max_size_bytes.is_some_and(|max| metadata.len() > max)
                {
                    return Ok(());
                }
            }
            if let Ok(rel_path) = path.strip_prefix(&root_path) {
                files.push(self.roots.qualify(&root_name, rel_path)?);
            }
            Ok(())
        };

        if opts.respect_gitignore {
            let mut builder = WalkBuilder::new(&base_path);
            builder
                .hidden(!opts.include_hidden)
                .git_ignore(true)
                .git_exclude(true)
                .max_depth(Some(max_depth));
            for entry in builder.build().flatten() {
                if entry.file_type().is_some_and(|ft| ft.is_file()) {
                    collect(entry.path())?;
                }
            }
        } else {
            let walker = WalkDir::new(&base_path)
                .max_depth(max_depth)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| {
                    opts.include_hidden
                        || e.depth() == 0
                        || !e.file_name().to_string_lossy().starts_with('.')
                });
            for entry in walker.flatten() {
                if entry.file_type().is_file() {
                    collect(entry.path())?;
                }
            }
        }
        files.sort_unstable();
        if opts.offset > 0 || opts.limit.is_some() {
            files = files
                .into_iter()
                .skip(opts.offset)
                .take(opts.limit.unwrap_or(usize::MAX))
                .collect();
        }
        Ok(files)
    }

    /// Find and replace across multiple files
    pub async fn find_and_replace(
        &self,
        pattern: String,
        replacement: String,
        options: Option<FindAndReplaceOptions>,
    ) -> Result<FindAndReplaceResult> {
        self.find_and_replace_for_root(None, pattern, replacement, options)
            .await
    }

    /// Find and replace across files discovered under one root.
    pub async fn find_and_replace_for_root(
        &self,
        root: Option<&str>,
        pattern: String,
        replacement: String,
        options: Option<FindAndReplaceOptions>,
    ) -> Result<FindAndReplaceResult> {
        let opts = options.unwrap_or_default();

        if !opts.dry_run {
            self.roots.require_write()?;
        }
        if pattern.is_empty() {
            return Err(Error::Other("Search pattern cannot be empty".to_string()));
        }

        let mut expression = if opts.regex {
            pattern
        } else {
            regex::escape(&pattern)
        };
        if opts.whole_word {
            expression = format!(r"\b(?:{expression})\b");
        }
        let matcher = regex::RegexBuilder::new(&expression)
            .case_insensitive(!opts.case_sensitive)
            .build()
            .map_err(|error| Error::InvalidInput {
                message: format!("Invalid search pattern: {error}"),
            })?;
        let mut files_scanned = 0;
        let mut files_modified = 0;
        let mut total_replacements = 0;
        let mut changes = Vec::new();
        let mut errors = Vec::new();

        let mut all_files = Vec::new();
        for path_pattern in &opts.paths {
            match self
                .list_files_recursive_for_root(root, Some(path_pattern.clone()), None)
                .await
            {
                Ok(files) => all_files.extend(files),
                Err(e) => errors.push(format!("Pattern '{}': {}", path_pattern, e)),
            }
        }

        all_files.sort();
        all_files.dedup();

        let max_files = opts
            .max_files
            .unwrap_or(self.config.max_batch_files)
            .min(self.config.max_batch_files);
        if all_files.len() > max_files {
            all_files.truncate(max_files);
        }

        self.check_rate_limit().await?;
        for file_path in all_files {
            files_scanned += 1;

            let content = match self.read_file_unchecked(&file_path).await {
                Ok(c) => c,
                Err(e) => {
                    errors.push(format!("{}: Failed to read - {}", file_path, e));
                    continue;
                }
            };

            let old_hash = compute_hash(&content);

            let mut new_content = String::with_capacity(content.len());
            let mut cursor = 0;
            let mut replacements = 0;
            for captures in matcher.captures_iter(&content) {
                let matched = captures.get(0).expect("capture zero is the entire match");
                new_content.push_str(&content[cursor..matched.start()]);
                if opts.regex {
                    captures.expand(&replacement, &mut new_content);
                } else {
                    new_content.push_str(&replacement);
                }
                self.check_write_size(new_content.len())?;
                cursor = matched.end();
                replacements += 1;
            }
            if replacements == 0 {
                continue;
            }
            new_content.push_str(&content[cursor..]);
            self.check_write_size(new_content.len())?;
            if new_content != content {
                let new_hash = compute_hash(&new_content);

                if !opts.dry_run
                    && let Err(e) = self.write_file_unchecked(&file_path, &new_content).await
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
        self.bulk_move_for_root(None, pattern, destination, options)
            .await
    }

    /// Bulk move files discovered under one root.
    pub async fn bulk_move_for_root(
        &self,
        root: Option<&str>,
        pattern: String,
        destination: String,
        options: Option<BulkOperationOptions>,
    ) -> Result<BulkOperationResult> {
        let opts = options.unwrap_or_default();
        let plan = self
            .plan_bulk(root, pattern, Some(destination), &opts)
            .await?;
        self.apply_bulk(plan, &opts).await
    }

    /// Bulk delete files matching a pattern
    pub async fn bulk_delete(
        &self,
        pattern: String,
        options: Option<BulkOperationOptions>,
    ) -> Result<BulkOperationResult> {
        self.bulk_delete_for_root(None, pattern, options).await
    }

    /// Bulk delete files discovered under one root.
    pub async fn bulk_delete_for_root(
        &self,
        root: Option<&str>,
        pattern: String,
        options: Option<BulkOperationOptions>,
    ) -> Result<BulkOperationResult> {
        let opts = options.unwrap_or_default();
        let plan = self.plan_bulk(root, pattern, None, &opts).await?;
        self.apply_bulk(plan, &opts).await
    }

    // Freeze the ordered, capped set before requesting permission. Never
    // rescan a glob after approval, as that could include newly created files.
    pub(crate) async fn plan_bulk(
        &self,
        root: Option<&str>,
        pattern: String,
        destination: Option<String>,
        opts: &BulkOperationOptions,
    ) -> Result<Vec<BulkOpDetails>> {
        if !opts.dry_run {
            self.roots.require_write()?;
        }
        let mut files = self
            .list_files_recursive_for_root(root, Some(pattern), None)
            .await?;
        files.sort();
        files.truncate(
            opts.max_files
                .unwrap_or(100)
                .min(self.config.max_batch_files),
        );
        let destination = match destination {
            Some(dir) => {
                if dir.is_empty() {
                    return Err(Error::InvalidInput {
                        message: "Destination cannot be empty".into(),
                    });
                }
                let path = if let Some(selector) = root
                    && !dir.starts_with('@')
                    && !Path::new(&dir).is_absolute()
                {
                    let target = self.roots.resolve_root_selector(selector)?;
                    self.roots
                        .qualify(&target.root_name, &target.relative_path.join(dir))?
                } else {
                    dir
                };
                let resolved = self.roots.resolve(&path)?;
                if resolved.path.exists() && !resolved.path.is_dir() {
                    return Err(Error::InvalidInput {
                        message: format!("Destination is not a directory: {path}"),
                    });
                }
                Some(resolved)
            }
            None => None,
        };
        let mut targets = std::collections::HashSet::new();
        let mut plan = Vec::with_capacity(files.len());
        for source in files {
            let destination = if let Some(dir) = &destination {
                let name = Path::new(&source)
                    .file_name()
                    .ok_or_else(|| Error::InvalidInput {
                        message: format!("Invalid source: {source}"),
                    })?;
                let dest = self
                    .roots
                    .qualify(&dir.root_name, &dir.relative_path.join(name))?;
                let entry = self.resolve_entry_path(&dest)?;
                if !targets.insert(entry.clone())
                    || tokio::fs::try_exists(&entry).await.map_err(Error::io)?
                    || entry.is_symlink()
                {
                    return Err(Error::InvalidInput {
                        message: format!(
                            "Bulk move would overwrite {dest}. Choose a different destination or narrow the pattern."
                        ),
                    });
                }
                Some(dest)
            } else {
                None
            };
            plan.push(BulkOpDetails {
                source,
                destination,
                success: true,
                error: None,
            });
        }
        Ok(plan)
    }

    pub(crate) async fn apply_bulk(
        &self,
        mut operations: Vec<BulkOpDetails>,
        opts: &BulkOperationOptions,
    ) -> Result<BulkOperationResult> {
        let mut errors = Vec::new();
        if !opts.dry_run {
            for op in &mut operations {
                let result = async {
                    if opts.create_snapshots {
                        let action = if op.destination.is_some() {
                            "move"
                        } else {
                            "delete"
                        };
                        self.snapshot(&op.source, Some(format!("Before bulk {action}")))
                            .await?;
                    }
                    match &op.destination {
                        Some(dest) => {
                            let entry = self.resolve_entry_path(dest)?;
                            if tokio::fs::try_exists(&entry).await.map_err(Error::io)?
                                || entry.is_symlink()
                            {
                                return Err(Error::InvalidInput {
                                    message: format!("Destination already exists: {dest}"),
                                });
                            }
                            self.move_file(&op.source, dest).await
                        }
                        None => self.delete_file(&op.source).await.map(|_| ()),
                    }
                }
                .await;
                if let Err(error) = result {
                    op.success = false;
                    let message = format!("{}: {error}", op.source);
                    op.error = Some(message.clone());
                    errors.push(message);
                }
            }
        }
        Ok(BulkOperationResult {
            success: errors.is_empty(),
            files_processed: operations.len(),
            files_succeeded: operations.len() - errors.len(),
            files_failed: errors.len(),
            operations,
            errors,
        })
    }

    /// Find large files over a size threshold
    pub async fn find_large_files(&self, size_threshold_bytes: u64) -> Result<Vec<LargeFileInfo>> {
        self.find_large_files_for_root(None, size_threshold_bytes)
            .await
    }

    /// Find large files under one root.
    pub async fn find_large_files_for_root(
        &self,
        root: Option<&str>,
        size_threshold_bytes: u64,
    ) -> Result<Vec<LargeFileInfo>> {
        let all_files = self.list_files_recursive_for_root(root, None, None).await?;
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

        large_files.sort_by_key(|f| std::cmp::Reverse(f.size_bytes));

        Ok(large_files)
    }

    /// Find duplicate files based on content hash
    pub async fn find_duplicates(&self) -> Result<DuplicateFilesResult> {
        self.find_duplicates_for_root(None).await
    }

    /// Find duplicate files under one root.
    pub async fn find_duplicates_for_root(
        &self,
        root: Option<&str>,
    ) -> Result<DuplicateFilesResult> {
        use tokio::io::AsyncReadExt;

        let all_files = self.list_files_recursive_for_root(root, None, None).await?;

        // Phase 1: Group candidate files by size; skip unique sizes without reading content.
        let mut size_groups: HashMap<u64, Vec<(String, PathBuf)>> = HashMap::new();
        for file_path in all_files {
            let resolved = self.resolve_path(&file_path)?;

            let Ok(metadata) = tokio::fs::metadata(&resolved).await else {
                continue;
            };
            if !metadata.is_file() || metadata.len() > self.config.max_file_size {
                continue;
            }

            size_groups
                .entry(metadata.len())
                .or_default()
                .push((file_path, resolved));
        }

        // Phase 2: Stream-hash only size-collision groups with a bounded chunk buffer.
        let mut hash_map: HashMap<String, Vec<(String, u64)>> = HashMap::new();
        const HASH_CHUNK_SIZE: usize = 64 * 1024;
        let mut buffer = vec![0u8; HASH_CHUNK_SIZE];

        for (_size, candidates) in size_groups {
            if candidates.len() < 2 {
                continue;
            }

            for (file_path, resolved) in candidates {
                let Ok(mut file) = tokio::fs::File::open(&resolved).await else {
                    continue;
                };
                let mut hasher = blake3::Hasher::new();
                let mut total_read = 0u64;
                let mut failed = false;

                loop {
                    match file.read(&mut buffer).await {
                        Ok(0) => break,
                        Ok(n) => {
                            total_read = total_read.saturating_add(n as u64);
                            hasher.update(&buffer[..n]);
                        }
                        Err(_) => {
                            failed = true;
                            break;
                        }
                    }
                }

                if !failed {
                    let hash_str = hasher.finalize().to_hex().to_string();
                    hash_map
                        .entry(hash_str)
                        .or_default()
                        .push((file_path, total_read));
                }
            }
        }

        let mut duplicate_groups = Vec::new();
        let mut total_duplicates = 0;
        let mut wasted_space = 0u64;

        for (hash, files_with_size) in hash_map {
            if files_with_size.len() > 1 {
                let size = files_with_size[0].1;
                let mut files: Vec<String> = files_with_size.into_iter().map(|(f, _)| f).collect();
                files.sort();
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

    /// Set a value in a JSON file using a dot/bracket mutation path.
    pub async fn json_set(
        &self,
        path: String,
        json_path: String,
        value: serde_json::Value,
    ) -> Result<JsonSetResult> {
        self.roots.require_write()?;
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

        let segments = match parse_json_path(&json_path) {
            Ok(segments) => segments,
            Err(error) => {
                return Ok(JsonSetResult {
                    success: false,
                    old_hash: old_hash.clone(),
                    new_hash: old_hash,
                    error: Some(format!("Invalid JSON path: {error}")),
                });
            }
        };

        if let Err(error) = set_json_path(&mut json, &segments, value) {
            return Ok(JsonSetResult {
                success: false,
                old_hash: old_hash.clone(),
                new_hash: old_hash,
                error: Some(format!("Failed to set `{json_path}`: {error}")),
            });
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
        self.roots.require_write()?;
        let content = self.read_file(&path).await?;
        let old_hash = compute_hash(&content);

        // Some MCP clients stringify object-valued arguments. Parse those
        // strings back into JSON instead of writing a quoted string as the
        // merged root value. Scalar patches are rejected because this tool's
        // contract is an object/array merge update.
        let updates = match updates {
            serde_json::Value::String(raw) => match serde_json::from_str(&raw) {
                Ok(parsed) => parsed,
                Err(error) => {
                    return Ok(JsonSetResult {
                        success: false,
                        old_hash: old_hash.clone(),
                        new_hash: old_hash,
                        error: Some(format!(
                            "Invalid updates string: expected a JSON object or array (for example {{\"key\":\"value\"}}), but parsing failed: {error}"
                        )),
                    });
                }
            },
            other => other,
        };
        if !matches!(
            updates,
            serde_json::Value::Object(_) | serde_json::Value::Array(_)
        ) {
            return Ok(JsonSetResult {
                success: false,
                old_hash: old_hash.clone(),
                new_hash: old_hash,
                error: Some(
                    "Invalid updates: expected a JSON object or array; scalar strings/numbers/booleans/null are not supported"
                        .to_string(),
                ),
            });
        }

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

        // RFC 7396 JSON Merge Patch: nested objects merge recursively,
        // arrays replace wholesale, and null removes an object member.
        json_patch::merge(&mut json, &updates);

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
        let requested_len = actual_end - actual_start;
        if requested_len > self.config.max_file_size {
            return Err(Error::InvalidInput {
                message: format!(
                    "Read range of {requested_len} bytes exceeds maximum allowed {} bytes",
                    self.config.max_file_size
                ),
            });
        }
        let read_len = usize::try_from(requested_len).map_err(|_| Error::InvalidInput {
            message: format!("Read range {requested_len} bytes exceeds addressable size"),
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
        let max_result_bytes = self.config.max_file_size;
        let mut result_bytes = 0u64;
        let mut has_more = false;

        // Track byte position manually to avoid stream_position() calls and potential errors
        let mut byte_pos = 0u64;

        loop {
            line_buf.clear();
            match reader.read_line(&mut line_buf).await {
                Ok(0) => break, // EOF
                Ok(bytes_read) => {
                    if current_line > target_end {
                        has_more = true;
                        break;
                    }

                    if current_line >= start_line && current_line <= target_end {
                        if !found_start {
                            found_start = true;
                            start_byte = byte_pos;
                        }
                        result_bytes = result_bytes.saturating_add(line_buf.len() as u64);
                        if result_bytes > max_result_bytes {
                            return Err(Error::InvalidInput {
                                message: format!(
                                    "Requested line range exceeds maximum allowed {} bytes",
                                    max_result_bytes
                                ),
                            });
                        }
                        result_lines.push(line_buf.clone());
                        end_byte = byte_pos + bytes_read as u64;
                    }

                    byte_pos += bytes_read as u64;
                    current_line += 1;
                }
                Err(e) => return Err(Error::io(e)),
            }
        }

        let content = result_lines.join("");

        Ok(PartialReadResult {
            content,
            start_byte,
            end_byte,
            total_size: file_size,
            truncated: has_more,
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
        let mut ends_with_newline: Option<bool> = None;

        while pos > 0 {
            let chunk_start = pos.saturating_sub(CHUNK_SIZE);
            let chunk_len = (pos - chunk_start) as usize;

            file.seek(std::io::SeekFrom::Start(chunk_start))
                .await
                .map_err(Error::io)?;
            let mut buffer = vec![0u8; chunk_len];
            file.read_exact(&mut buffer).await.map_err(Error::io)?;

            let trailing_nl =
                *ends_with_newline.get_or_insert_with(|| buffer.last() == Some(&b'\n'));
            let needed = if trailing_nl {
                lines.saturating_add(1)
            } else {
                lines
            };

            // Find newlines in reverse order
            for (i, &byte) in buffer.iter().enumerate().rev() {
                if byte == b'\n' {
                    newline_positions.push(chunk_start + i as u64);
                    if newline_positions.len() >= needed {
                        break;
                    }
                }
            }

            if newline_positions.len() >= needed {
                break;
            }
            pos = chunk_start;
        }

        // If the file ends with `\n`, we need the (lines + 1)-th newline from the end;
        // otherwise we need the lines-th newline from the end.
        let boundary_index = if ends_with_newline.unwrap_or(false) {
            lines
        } else {
            lines - 1
        };

        // Determine start position (use safe indexing)
        let start_byte = newline_positions
            .get(boundary_index)
            .map(|&pos| pos + 1)
            .unwrap_or(0);

        // Read the content
        file.seek(std::io::SeekFrom::Start(start_byte))
            .await
            .map_err(Error::io)?;
        let tail_len = file_size - start_byte;
        if tail_len > self.config.max_file_size {
            return Err(Error::InvalidInput {
                message: format!(
                    "Tail content of {tail_len} bytes exceeds maximum allowed {} bytes",
                    self.config.max_file_size
                ),
            });
        }
        let read_len = usize::try_from(tail_len).map_err(|_| Error::InvalidInput {
            message: format!("Tail content {tail_len} bytes exceeds addressable size"),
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
        if total_lines <= head_lines.saturating_add(tail_lines) {
            self.check_file_size(&resolved).await?;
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
        self.check_write_size(chunks.iter().map(String::len).sum())?;
        self.write_file(path, &chunks.concat()).await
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

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, turbomcp::schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "lowercase")]
#[serde(deny_unknown_fields)]
#[schemars(crate = "turbomcp::schemars")]
pub enum BatchEditOp {
    Edit {
        path: String,
        edits: String,
        expected_hash: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    #[serde(rename = "insert_lines")]
    InsertLines {
        path: String,
        line: usize,
        content: String,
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
    pub root: String,
    pub roots: Vec<RootInfo>,
    pub exists: bool,
    pub is_directory: bool,
    pub can_read: bool,
    pub can_write: bool,
    pub canonical_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_store_status: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, turbomcp::schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(crate = "turbomcp::schemars")]
pub struct ListFilesOptions {
    pub max_depth: Option<usize>,
    pub include_hidden: bool,
    pub respect_gitignore: bool,
    pub file_types: Option<Vec<String>>,
    /// Exclusion globs relative to the selected directory.
    pub exclude: Vec<String>,
    /// Inclusive lower bound on file size.
    pub min_size_bytes: Option<u64>,
    /// Inclusive upper bound on file size.
    pub max_size_bytes: Option<u64>,
    /// Skip this many matching paths in lexical order.
    pub offset: usize,
    /// Return at most this many matching paths in lexical order.
    pub limit: Option<usize>,
}

impl Default for ListFilesOptions {
    fn default() -> Self {
        Self {
            max_depth: None,
            include_hidden: false,
            respect_gitignore: true,
            file_types: None,
            exclude: Vec::new(),
            min_size_bytes: None,
            max_size_bytes: None,
            offset: 0,
            limit: None,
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

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, turbomcp::schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(crate = "turbomcp::schemars")]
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

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, turbomcp::schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(crate = "turbomcp::schemars")]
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

fn find_matches_in_content(content: &str, pattern: &str) -> Vec<SearchMatch> {
    use stringzilla::stringzilla::StringZillableBinary;

    if content.is_empty() || pattern.is_empty() {
        return Vec::new();
    }

    let mut matches = Vec::new();
    let mut offset = 0;
    let mut scan_pos = 0;
    let mut current_line = 1usize;
    let mut current_column = 1usize;

    while offset < content.len() {
        let Some(pos) = content[offset..].sz_find(pattern) else {
            break;
        };
        let absolute_pos = offset + pos;

        for byte in content[scan_pos..absolute_pos].bytes() {
            if byte == b'\n' {
                current_line += 1;
                current_column = 1;
            } else if (byte & 0xC0) != 0x80 {
                current_column += 1;
            }
        }
        scan_pos = absolute_pos;

        let context_start = absolute_pos.saturating_sub(50);
        let context_end = (absolute_pos + pattern.len() + 50).min(content.len());
        let context = utf8_snippet(content, context_start, context_end);

        matches.push(SearchMatch {
            line: current_line,
            column: current_column,
            byte_offset: absolute_pos,
            context,
        });

        offset = absolute_pos + pattern.len();
    }

    matches
}

fn utf8_snippet(content: &str, start: usize, end: usize) -> String {
    let start = floor_char_boundary(content, start.min(content.len()));
    let end = ceil_char_boundary(content, end.min(content.len()));
    content[start..end].to_string()
}

fn floor_char_boundary(content: &str, mut idx: usize) -> usize {
    while idx > 0 && !content.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(content: &str, mut idx: usize) -> usize {
    while idx < content.len() && !content.is_char_boundary(idx) {
        idx += 1;
    }
    idx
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
    async fn test_edit_file_enforces_size_limit_before_reading() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let tools = FileTools::with_config(
            temp_dir.path(),
            FileToolsConfig {
                max_file_size: 8,
                ..Default::default()
            },
        );
        std::fs::write(temp_dir.path().join("large.txt"), "more than eight bytes").unwrap();

        let result = tools
            .edit_file(
                "large.txt",
                "<<<<<<< SEARCH\nmore\n=======\nless\n>>>>>>> REPLACE",
                None,
                false,
            )
            .await;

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
                assert!(path.starts_with(crate::storage::profiles_dir().unwrap().join("db")));
                assert!(!temp_dir.path().join(".turboedit").exists());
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

    #[cfg(unix)]
    #[test]
    fn local_snapshot_symlink_is_ignored() {
        let workspace = tempfile::TempDir::new().unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        let outside_target = outside.path().join("new-state");
        std::os::unix::fs::symlink(&outside_target, workspace.path().join(".turboedit")).unwrap();

        let tools = FileTools::new(workspace.path());

        assert!(!outside_target.exists());
        assert!(matches!(
            tools.snapshot_store_status(),
            SnapshotStoreStatus::Persistent(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn snapshot_storage_is_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;

        let workspace = tempfile::TempDir::new().unwrap();
        let tools = FileTools::new(workspace.path());
        let SnapshotStoreStatus::Persistent(db) = tools.snapshot_store_status() else {
            panic!("expected persistent storage");
        };
        let directory_mode = std::fs::metadata(db.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let database_mode = std::fs::metadata(&db).unwrap().permissions().mode() & 0o777;
        let marker_mode = std::fs::metadata(db.parent().unwrap().join("roots.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let lock_mode = std::fs::metadata(db.parent().unwrap().parent().unwrap().join(".lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(directory_mode, 0o700);
        assert_eq!(database_mode, 0o600);
        assert_eq!(marker_mode, 0o600);
        assert_eq!(lock_mode, 0o600);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_write_file_is_atomic_and_preserves_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp_dir = tempfile::TempDir::new().unwrap();
        let path = temp_dir.path().join("config.txt");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o751)).unwrap();

        let tools = FileTools::new(temp_dir.path());
        tools.write_file("config.txt", "new").await.unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o751);

        let temporary_files: Vec<_> = std::fs::read_dir(temp_dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with(".config.txt.") && name.ends_with(".tmp")
            })
            .collect();
        assert!(temporary_files.is_empty());
    }

    #[tokio::test]
    async fn json_merge_accepts_stringified_object_updates() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let tools = FileTools::new(temp_dir.path());
        tools
            .write_file(
                "config.json",
                r#"{"name":"demo","nested":{"a":1},"remove":true}"#,
            )
            .await
            .unwrap();

        let result = tools
            .json_merge(
                "config.json".to_string(),
                serde_json::Value::String(r#"{"nested":{"b":2},"remove":null}"#.to_string()),
            )
            .await
            .unwrap();

        assert!(result.success, "{:?}", result.error);
        let merged: serde_json::Value =
            serde_json::from_str(&tools.read_file("config.json").await.unwrap()).unwrap();
        assert_eq!(merged["name"], "demo");
        assert_eq!(merged["nested"], serde_json::json!({"a": 1, "b": 2}));
        assert!(merged.get("remove").is_none());
    }

    #[tokio::test]
    async fn json_merge_rejects_scalar_string_updates() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let tools = FileTools::new(temp_dir.path());
        tools
            .write_file("config.json", r#"{"name":"demo"}"#)
            .await
            .unwrap();

        let result = tools
            .json_merge(
                "config.json".to_string(),
                serde_json::Value::String("not a JSON object".to_string()),
            )
            .await
            .unwrap();

        assert!(!result.success);
        assert!(
            result
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("expected a JSON object or array")
        );
        assert_eq!(
            tools.read_file("config.json").await.unwrap(),
            r#"{"name":"demo"}"#
        );
    }

    #[tokio::test]
    async fn mutation_hashes_resolve_without_polluting_snapshot_lists() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let tools = FileTools::new(temp_dir.path());
        tools.write_file("doc.txt", "one\n").await.unwrap();
        assert!(tools.list_snapshots("doc.txt").await.unwrap().is_empty());

        let edited = tools
            .edit_file(
                "doc.txt",
                "<<<<<<< SEARCH\none\n=======\ntwo\n>>>>>>> REPLACE",
                None,
                false,
            )
            .await
            .unwrap();
        let diff = tools
            .diff_versions("doc.txt", &edited.old_hash, &edited.new_hash)
            .await
            .unwrap();
        assert!(diff.contains("-one"));
        assert!(diff.contains("+two"));
        assert!(tools.list_snapshots("doc.txt").await.unwrap().is_empty());

        let patch = tools.create_patch("doc.txt", "two\nthree\n").await.unwrap();
        let applied = tools.apply_patch("doc.txt", &patch).await.unwrap();
        assert_eq!(
            tools
                .load_snapshot_content("doc.txt", &applied.new_hash)
                .await
                .unwrap(),
            "two\nthree\n"
        );
        assert!(
            tools
                .diff_versions("doc.txt", &applied.old_hash, &applied.new_hash)
                .await
                .unwrap()
                .contains("+three")
        );
        assert!(
            tools
                .merge_file("doc.txt", &applied.new_hash, "two\nthree\ntheir\n")
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn output_limits_and_regex_case_apply_to_previews_and_writes() {
        let dir = tempfile::tempdir().unwrap();
        let tools = FileTools::with_config(
            dir.path(),
            FileToolsConfig {
                max_file_size: 8,
                ..Default::default()
            },
        );
        assert!(tools.write_file("new/file", "123456789").await.is_err());
        assert!(!dir.path().join("new").exists());
        tools.write_file("a.txt", "Aa a").await.unwrap();
        let opts = FindAndReplaceOptions {
            regex: true,
            case_sensitive: false,
            paths: vec!["*.txt".into()],
            ..Default::default()
        };
        for dry_run in [true, false] {
            assert!(
                tools
                    .find_and_replace(
                        "(a)".into(),
                        "$1$1$1".into(),
                        Some(FindAndReplaceOptions {
                            dry_run,
                            ..opts.clone()
                        })
                    )
                    .await
                    .is_err()
            );
            assert_eq!(tools.read_file("a.txt").await.unwrap(), "Aa a");
        }
        let result = tools
            .find_and_replace("a".into(), "x".into(), Some(opts))
            .await
            .unwrap();
        assert_eq!(result.total_replacements, 3);
        assert_eq!(tools.read_file("a.txt").await.unwrap(), "xx x");
    }

    #[test]
    fn snapshot_storage_does_not_modify_legacy_state() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join(".turboedit");
        std::fs::create_dir(&local).unwrap();
        let ignore = local.join(".gitignore");
        std::fs::write(&ignore, "custom").unwrap();
        drop(FileTools::new(dir.path()));
        assert_eq!(std::fs::read_to_string(ignore).unwrap(), "custom");
        assert_eq!(std::fs::read_dir(local).unwrap().count(), 1);
    }
}
