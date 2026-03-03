//! OpenTelemetry metrics for TurboEdit operations
//!
//! Provides comprehensive observability including:
//! - Operation latency histograms
//! - Operation success/failure counters
//! - File size histograms
//! - Concurrent operation gauges
//! - Rate limiting metrics

use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, Meter, UpDownCounter},
};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Global metrics instance
static METRICS: OnceLock<TurboEditMetrics> = OnceLock::new();

/// Initialize metrics with the given meter
pub fn init_metrics(meter: &Meter) -> &'static TurboEditMetrics {
    METRICS.get_or_init(|| TurboEditMetrics::new(meter))
}

/// Get the global metrics instance (returns None if not initialized)
pub fn get_metrics() -> Option<&'static TurboEditMetrics> {
    METRICS.get()
}

/// TurboEdit operation metrics
pub struct TurboEditMetrics {
    // Operation counters
    pub operations_total: Counter<u64>,
    pub operations_success: Counter<u64>,
    pub operations_failed: Counter<u64>,

    // Latency histograms (in milliseconds)
    pub operation_latency_ms: Histogram<f64>,

    // File metrics
    pub file_size_bytes: Histogram<u64>,
    pub files_processed: Counter<u64>,
    pub bytes_read: Counter<u64>,
    pub bytes_written: Counter<u64>,

    // Concurrent operations
    pub concurrent_operations: UpDownCounter<i64>,

    // Edit-specific metrics
    pub edit_blocks_processed: Counter<u64>,
    pub edit_fuzzy_matches: Counter<u64>,
    pub edit_exact_matches: Counter<u64>,
    pub merge_conflicts: Counter<u64>,

    // Snapshot metrics
    pub snapshots_created: Counter<u64>,
    pub snapshots_restored: Counter<u64>,
    pub snapshot_storage_bytes: AtomicU64,

    // Rate limiting
    pub rate_limit_hits: Counter<u64>,

    // Error breakdown
    pub errors_by_type: Counter<u64>,
}

impl TurboEditMetrics {
    /// Create a new metrics instance
    pub fn new(meter: &Meter) -> Self {
        Self {
            operations_total: meter
                .u64_counter("turboedit.operations.total")
                .with_description("Total number of operations attempted")
                .build(),

            operations_success: meter
                .u64_counter("turboedit.operations.success")
                .with_description("Number of successful operations")
                .build(),

            operations_failed: meter
                .u64_counter("turboedit.operations.failed")
                .with_description("Number of failed operations")
                .build(),

            operation_latency_ms: meter
                .f64_histogram("turboedit.operations.latency_ms")
                .with_description("Operation latency in milliseconds")
                .with_unit("ms")
                .build(),

            file_size_bytes: meter
                .u64_histogram("turboedit.files.size_bytes")
                .with_description("Size of files processed")
                .with_unit("bytes")
                .build(),

            files_processed: meter
                .u64_counter("turboedit.files.processed")
                .with_description("Total files processed")
                .build(),

            bytes_read: meter
                .u64_counter("turboedit.io.bytes_read")
                .with_description("Total bytes read from disk")
                .with_unit("bytes")
                .build(),

            bytes_written: meter
                .u64_counter("turboedit.io.bytes_written")
                .with_description("Total bytes written to disk")
                .with_unit("bytes")
                .build(),

            concurrent_operations: meter
                .i64_up_down_counter("turboedit.operations.concurrent")
                .with_description("Current number of concurrent operations")
                .build(),

            edit_blocks_processed: meter
                .u64_counter("turboedit.edit.blocks_processed")
                .with_description("Number of SEARCH/REPLACE blocks processed")
                .build(),

            edit_fuzzy_matches: meter
                .u64_counter("turboedit.edit.fuzzy_matches")
                .with_description("Number of fuzzy matches performed")
                .build(),

            edit_exact_matches: meter
                .u64_counter("turboedit.edit.exact_matches")
                .with_description("Number of exact matches performed")
                .build(),

            merge_conflicts: meter
                .u64_counter("turboedit.merge.conflicts")
                .with_description("Number of merge conflicts encountered")
                .build(),

            snapshots_created: meter
                .u64_counter("turboedit.snapshots.created")
                .with_description("Number of snapshots created")
                .build(),

            snapshots_restored: meter
                .u64_counter("turboedit.snapshots.restored")
                .with_description("Number of snapshots restored")
                .build(),

            snapshot_storage_bytes: AtomicU64::new(0),

            rate_limit_hits: meter
                .u64_counter("turboedit.rate_limit.hits")
                .with_description("Number of rate limit rejections")
                .build(),

            errors_by_type: meter
                .u64_counter("turboedit.errors.by_type")
                .with_description("Errors categorized by type")
                .build(),
        }
    }

    /// Record an operation start (returns guard for automatic completion tracking)
    pub fn operation_start(&self, operation: &str) -> OperationGuard<'_> {
        self.operations_total
            .add(1, &[KeyValue::new("operation", operation.to_string())]);
        self.concurrent_operations
            .add(1, &[KeyValue::new("operation", operation.to_string())]);
        OperationGuard {
            metrics: self,
            operation: operation.to_string(),
            start: Instant::now(),
            recorded: false,
        }
    }

    /// Record operation success
    pub fn record_success(&self, operation: &str, latency_ms: f64) {
        let attrs = [KeyValue::new("operation", operation.to_string())];
        self.operations_success.add(1, &attrs);
        self.operation_latency_ms.record(latency_ms, &attrs);
    }

    /// Record operation failure
    pub fn record_failure(&self, operation: &str, error_type: &str) {
        self.operations_failed
            .add(1, &[KeyValue::new("operation", operation.to_string())]);
        self.errors_by_type.add(
            1,
            &[
                KeyValue::new("operation", operation.to_string()),
                KeyValue::new("error_type", error_type.to_string()),
            ],
        );
    }

    /// Record file I/O
    pub fn record_file_io(&self, operation: &str, size: u64, is_write: bool) {
        self.files_processed
            .add(1, &[KeyValue::new("operation", operation.to_string())]);
        self.file_size_bytes
            .record(size, &[KeyValue::new("operation", operation.to_string())]);
        if is_write {
            self.bytes_written.add(size, &[]);
        } else {
            self.bytes_read.add(size, &[]);
        }
    }

    /// Record edit operation details
    pub fn record_edit(&self, blocks: u64, fuzzy: u64, exact: u64) {
        self.edit_blocks_processed.add(blocks, &[]);
        self.edit_fuzzy_matches.add(fuzzy, &[]);
        self.edit_exact_matches.add(exact, &[]);
    }

    /// Record merge conflict
    pub fn record_merge_conflict(&self) {
        self.merge_conflicts.add(1, &[]);
    }

    /// Record snapshot creation
    pub fn record_snapshot_created(&self, size_bytes: u64) {
        self.snapshots_created.add(1, &[]);
        self.snapshot_storage_bytes
            .fetch_add(size_bytes, Ordering::Relaxed);
    }

    /// Record snapshot restoration
    pub fn record_snapshot_restored(&self) {
        self.snapshots_restored.add(1, &[]);
    }

    /// Record rate limit hit
    pub fn record_rate_limit_hit(&self, operation: &str) {
        self.rate_limit_hits
            .add(1, &[KeyValue::new("operation", operation.to_string())]);
    }

    /// Get current snapshot storage size
    pub fn get_snapshot_storage_bytes(&self) -> u64 {
        self.snapshot_storage_bytes.load(Ordering::Relaxed)
    }
}

/// RAII guard for tracking operation completion
pub struct OperationGuard<'a> {
    metrics: &'a TurboEditMetrics,
    operation: String,
    start: Instant,
    recorded: bool,
}

impl<'a> OperationGuard<'a> {
    /// Mark operation as successful
    pub fn success(mut self) {
        let latency = self.start.elapsed().as_secs_f64() * 1000.0;
        self.metrics.record_success(&self.operation, latency);
        self.recorded = true;
    }

    /// Mark operation as failed
    pub fn failure(mut self, error_type: &str) {
        self.metrics.record_failure(&self.operation, error_type);
        self.recorded = true;
    }

    /// Get elapsed time
    pub fn elapsed_ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }
}

impl Drop for OperationGuard<'_> {
    fn drop(&mut self) {
        // Decrement concurrent counter
        self.metrics
            .concurrent_operations
            .add(-1, &[KeyValue::new("operation", self.operation.clone())]);

        // If not explicitly recorded, treat as failure (likely panic)
        if !self.recorded {
            self.metrics
                .record_failure(&self.operation, "unrecorded_completion");
        }
    }
}

/// Metrics summary for health check endpoint
#[derive(Debug, Clone, serde::Serialize)]
pub struct MetricsSummary {
    pub snapshot_storage_bytes: u64,
    pub status: &'static str,
}

impl MetricsSummary {
    /// Create a summary from the current metrics state
    pub fn from_metrics(metrics: &TurboEditMetrics) -> Self {
        Self {
            snapshot_storage_bytes: metrics.get_snapshot_storage_bytes(),
            status: "collecting",
        }
    }

    /// Create a placeholder when metrics are not initialized
    pub fn unavailable() -> Self {
        Self {
            snapshot_storage_bytes: 0,
            status: "not_initialized",
        }
    }
}
