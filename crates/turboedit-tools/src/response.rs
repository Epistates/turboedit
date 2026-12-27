//! Standard response pattern for LLM-friendly outputs

use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Standardized response envelope for all tools (LLM-optimized)
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct StandardResponse<T: Serialize> {
    /// Operation name for context
    pub operation: String,
    /// Was the operation successful?
    pub success: bool,
    /// The actual result data
    pub data: T,
    /// Count of items in result (if applicable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// How long the operation took in milliseconds
    #[serde(skip_serializing_if = "Option::is_none")]
    pub took_ms: Option<u64>,
    /// Error message if not successful
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Machine-readable error code if not successful
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// Non-fatal warnings or notes
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Suggested next operations
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next_steps: Vec<String>,
    /// Flexible metadata for extensibility
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub meta: serde_json::Map<String, serde_json::Value>,
}

impl<T: Serialize> StandardResponse<T> {
    /// Create a new standard response
    pub fn new(operation: impl Into<String>, data: T) -> Self {
        Self {
            operation: operation.into(),
            success: true,
            data,
            count: None,
            took_ms: None,
            error: None,
            error_code: None,
            warnings: vec![],
            next_steps: vec![],
            meta: serde_json::Map::new(),
        }
    }

    /// Create a success response with automatic timing
    pub fn success(operation: impl Into<String>, data: T, start: Instant) -> Self {
        Self {
            operation: operation.into(),
            success: true,
            data,
            count: None,
            took_ms: Some(start.elapsed().as_millis() as u64),
            error: None,
            error_code: None,
            warnings: vec![],
            next_steps: vec![],
            meta: serde_json::Map::new(),
        }
    }

    /// Set success flag
    pub fn with_success(mut self, success: bool) -> Self {
        self.success = success;
        self
    }

    /// Set machine-readable error code
    pub fn with_error_code(mut self, code: impl Into<String>) -> Self {
        self.error_code = Some(code.into());
        self
    }

    /// Set item count
    pub fn with_count(mut self, count: usize) -> Self {
        self.count = Some(count);
        self
    }

    /// Set operation time
    pub fn with_duration(mut self, ms: u64) -> Self {
        self.took_ms = Some(ms);
        self
    }

    /// Add a warning
    pub fn with_warning(mut self, warning: impl Into<String>) -> Self {
        self.warnings.push(warning.into());
        self
    }

    /// Add multiple warnings
    pub fn with_warnings(mut self, warnings: Vec<String>) -> Self {
        self.warnings.extend(warnings);
        self
    }

    /// Add suggested next step
    pub fn with_next_step(mut self, step: impl Into<String>) -> Self {
        self.next_steps.push(step.into());
        self
    }

    /// Add multiple next steps
    pub fn with_next_steps(mut self, steps: Vec<String>) -> Self {
        self.next_steps.extend(steps);
        self
    }

    /// Add metadata value
    pub fn with_meta(mut self, key: impl Into<String>, value: serde_json::Value) -> Self {
        self.meta.insert(key.into(), value);
        self
    }

    /// Serialize to JSON
    pub fn to_json(self) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::to_value(self)
    }
}

impl StandardResponse<serde_json::Value> {
    /// Create an error response
    pub fn error(operation: impl Into<String>, error: &str, start: Instant) -> Self {
        Self {
            operation: operation.into(),
            success: false,
            data: serde_json::Value::Null,
            count: None,
            took_ms: Some(start.elapsed().as_millis() as u64),
            error: Some(error.to_string()),
            error_code: None,
            warnings: vec![],
            next_steps: vec![],
            meta: serde_json::Map::new(),
        }
    }
}
