//! Permission policy engine for risky operations.
//!
//! Tools that mutate state outside the working directory or invoke external
//! processes route through [`PolicyEngine::check`] before doing anything.
//! Decisions come from three layers, in order:
//!
//! 1. **Auto-approve** — set when the operator is running in a non-interactive
//!    environment (CI, batch jobs) and accepts every risk.
//! 2. **Deny / allow lists** — exact name match against the binary or git
//!    subcommand. Deny wins.
//! 3. **Default policy** — `Allow`, `Deny`, or `Elicit`. `Elicit` asks the
//!    user via MCP `elicitation/create` when the request carries a
//!    bidirectional session; otherwise it falls back to `Deny`.

use std::fmt;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use turbomcp::neutral::{ElicitAction, ElicitParams};
use turbomcp::prelude::{CallToolContext, McpError};

/// Boxed MCP error so control-flow signals such as the MRTR `InputRequired`
/// sentinel survive the tool layer's `Box<dyn Error>` result type.
#[derive(Debug)]
pub struct McpProtocolError(pub McpError);

impl fmt::Display for McpProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for McpProtocolError {}

/// What the engine decided.
#[derive(Debug, Clone)]
pub enum PermissionDecision {
    /// Action may proceed.
    Allow,
    /// Action must not proceed; carries a human-readable reason.
    Deny(String),
}

impl PermissionDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow)
    }

    pub fn deny_reason(&self) -> Option<&str> {
        match self {
            Self::Allow => None,
            Self::Deny(r) => Some(r.as_str()),
        }
    }
}

/// A risk-bearing action the policy engine evaluates.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    /// Spawn a child process.
    Exec {
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
    },
    /// Bulk-delete files matching a glob.
    BulkDelete { pattern: String, count: usize },
    /// Bulk-move files matching a glob.
    BulkMove {
        pattern: String,
        destination: String,
        count: usize,
    },
    /// Mutating git operation (commit, add, checkout, reset, branch -D, …).
    GitWrite {
        operation: String,
        args: Vec<String>,
    },
    /// Catch-all for ad-hoc risky operations.
    Destructive { description: String },
}

impl Action {
    /// One-line, human-readable summary used in elicitation prompts.
    pub fn describe(&self) -> String {
        match self {
            Self::Exec { command, args, cwd } => {
                let argline = if args.is_empty() {
                    command.clone()
                } else {
                    format!("{} {}", command, args.join(" "))
                };
                match cwd {
                    Some(c) => format!("Run `{}` (cwd: {})", argline, c),
                    None => format!("Run `{}`", argline),
                }
            }
            Self::BulkDelete { pattern, count } => {
                format!("Delete {} file(s) matching `{}`", count, pattern)
            }
            Self::BulkMove {
                pattern,
                destination,
                count,
            } => format!(
                "Move {} file(s) matching `{}` to `{}`",
                count, pattern, destination
            ),
            Self::GitWrite { operation, args } => {
                if args.is_empty() {
                    format!("git {}", operation)
                } else {
                    format!("git {} {}", operation, args.join(" "))
                }
            }
            Self::Destructive { description } => description.clone(),
        }
    }

    /// The "kind" the engine matches against allow/deny lists.
    /// For `Exec` this is the binary basename; for `GitWrite` it's the
    /// subcommand. For everything else it's the variant tag.
    pub fn key(&self) -> String {
        match self {
            Self::Exec { command, .. } => normalize_exec_key(command, cfg!(windows)),
            Self::GitWrite { operation, .. } => format!("git:{}", operation),
            Self::BulkDelete { .. } => "bulk_delete".into(),
            Self::BulkMove { .. } => "bulk_move".into(),
            Self::Destructive { .. } => "destructive".into(),
        }
    }
}

impl PolicyConfig {
    /// Append additional allowed action keys, skipping duplicates.
    pub fn with_extra_allow(mut self, keys: impl IntoIterator<Item = String>) -> Self {
        for key in keys {
            if !self.allowlist.contains(&key) {
                self.allowlist.push(key);
            }
        }
        self
    }

    /// Append additional denied action keys, skipping duplicates.
    pub fn with_extra_deny(mut self, keys: impl IntoIterator<Item = String>) -> Self {
        for key in keys {
            if !self.denylist.contains(&key) {
                self.denylist.push(key);
            }
        }
        self
    }
}

/// Default decision when no list matches.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DefaultPolicy {
    Allow,
    Deny,
    Elicit,
}

/// Configuration for the permission policy engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyConfig {
    /// Default decision when nothing else applies.
    pub default: DefaultPolicy,
    /// Action keys (see [`Action::key`]) that are always permitted.
    pub allowlist: Vec<String>,
    /// Action keys that are always denied. Wins over `allowlist`.
    pub denylist: Vec<String>,
    /// Bypass the policy entirely (use only in trusted automation).
    pub auto_approve: bool,
    /// Elicitation timeout in seconds (0 = no timeout).
    pub elicit_timeout_secs: u64,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            default: DefaultPolicy::Elicit,
            allowlist: default_allowlist(),
            denylist: default_denylist(),
            auto_approve: false,
            elicit_timeout_secs: 120,
        }
    }
}

/// Common local build and inspection tools we let through without prompting.
/// Edit through config — these defaults intentionally exclude tools with
/// broad mutation surfaces that have dedicated typed TurboEdit wrappers.
fn default_allowlist() -> Vec<String> {
    [
        // Rust
        "cargo",
        "rustc",
        "rustfmt",
        "clippy",
        "rustup",
        // JS/TS
        "node",
        "npm",
        "pnpm",
        "yarn",
        "bun",
        "tsc",
        "eslint",
        "prettier",
        // Python
        "python",
        "python3",
        "pip",
        "pip3",
        "pytest",
        "ruff",
        "mypy",
        "black",
        "uv",
        // Go
        "go",
        "gofmt",
        "golangci-lint",
        // Java/Kotlin
        "javac",
        "java",
        "gradle",
        "mvn",
        // Build / make
        "make",
        "cmake",
        "bazel",
        "buck",
        // Read-only inspection
        "ls",
        "pwd",
        "echo",
        "cat",
        "head",
        "tail",
        "wc",
        "file",
        "stat",
        "find",
        "grep",
        "rg",
        "fd",
        "tree",
        "which",
        "type",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

fn default_denylist() -> Vec<String> {
    [
        // Filesystem destruction — prefer the typed tools
        "rm", "rmdir", "dd", "shred", "mkfs", "fdisk", "diskutil",
        // Privilege escalation
        "sudo", "doas", "su", "runas", // System control
        "shutdown", "reboot", "halt", "poweroff", "init",
        // Networking with side effects
        "iptables", "ufw", "pfctl",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

/// Normalize an executable command string into the key matched against
/// allow/deny lists. When `strip_win_exts` is true (Windows), splits on both
/// `/` and `\`, lowercases ASCII, and strips `.exe`, `.cmd`, `.bat`, `.com`.
pub fn normalize_exec_key(command: &str, strip_win_exts: bool) -> String {
    let base = if strip_win_exts {
        command.rsplit(['/', '\\']).next().unwrap_or(command)
    } else {
        Path::new(command)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(command)
    };
    if !strip_win_exts {
        return base.to_string();
    }
    let lower = base.to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stem) = lower.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    lower
}

/// Engine that evaluates an [`Action`] against a [`PolicyConfig`] and, when
/// configured, asks the connected MCP client for explicit user approval.
#[derive(Debug, Clone)]
pub struct PolicyEngine {
    config: Arc<RwLock<PolicyConfig>>,
}

impl Default for PolicyEngine {
    fn default() -> Self {
        Self::new(PolicyConfig::default())
    }
}

impl PolicyEngine {
    pub fn new(config: PolicyConfig) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
        }
    }

    /// Snapshot the current config (useful for `health_check`).
    pub fn snapshot(&self) -> PolicyConfig {
        self.config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replace the config wholesale.
    pub fn set_config(&self, cfg: PolicyConfig) {
        *self
            .config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = cfg;
    }

    /// Decide whether `action` may proceed.
    ///
    /// Pass `Some(ctx)` from a tool body so the engine can fall back to
    /// elicitation. Pass `None` from CLI / direct invocations — those run
    /// with the static allow/deny rules and the default policy only.
    pub async fn check(
        &self,
        ctx: Option<&CallToolContext>,
        action: &Action,
    ) -> Result<PermissionDecision, McpError> {
        let config = self.snapshot();

        if config.auto_approve {
            return Ok(PermissionDecision::Allow);
        }

        let key = action.key();

        if config.denylist.iter().any(|d| d == &key) {
            return Ok(PermissionDecision::Deny(format!(
                concat!(
                    "`{}` is on the denylist; use a typed turboedit tool instead. ",
                    "Inspect the effective policy with health_check or get_policy."
                ),
                key
            )));
        }

        if config.allowlist.iter().any(|a| a == &key) {
            return Ok(PermissionDecision::Allow);
        }

        match config.default {
            DefaultPolicy::Allow => Ok(PermissionDecision::Allow),
            DefaultPolicy::Deny => Ok(PermissionDecision::Deny(format!(
                concat!(
                    "`{}` is not on the allowlist and the default policy is `deny`. ",
                    "Add it to the allowlist or change the default policy; ",
                    "inspect the effective policy with health_check or get_policy."
                ),
                key
            ))),
            DefaultPolicy::Elicit => self.elicit(ctx, action).await,
        }
    }

    /// Ask the user via MCP elicitation. If no client channel is attached
    /// (e.g. CLI invocation, a client that did not advertise elicitation),
    /// fall back to a deny. The `InputRequired` sentinel is propagated so the
    /// transport can drive the MRTR round trip.
    async fn elicit(
        &self,
        ctx: Option<&CallToolContext>,
        action: &Action,
    ) -> Result<PermissionDecision, McpError> {
        let Some(ctx) = ctx else {
            return Ok(PermissionDecision::Deny(format!(
                concat!(
                    "`{}` is not on the allowlist and this session cannot prompt for ",
                    "approval (the MCP client did not provide elicitation). Add `{}` ",
                    "to the policy allowlist, change the default policy, or restart ",
                    "the server with --auto-approve. Inspect the effective policy ",
                    "with health_check or get_policy."
                ),
                action.key(),
                action.key()
            )));
        };

        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "approve": {
                    "type": "boolean",
                    "title": "Approve",
                    "description": "Allow this action to proceed?"
                }
            },
            "required": ["approve"]
        });
        let message = format!(
            "TurboEdit needs permission to: {}\n\nApprove?",
            action.describe()
        );

        let params = ElicitParams::new(message, schema);
        let timeout_secs = self.snapshot().elicit_timeout_secs;
        let elicit = ctx.client.elicit("turboedit.permission", params);
        let outcome = if timeout_secs == 0 {
            elicit.await
        } else {
            match tokio::time::timeout(Duration::from_secs(timeout_secs), elicit).await {
                Ok(result) => result,
                Err(_) => {
                    return Ok(PermissionDecision::Deny(format!(
                        concat!(
                            "Permission request for `{}` timed out waiting for user ",
                            "approval. Add it to the policy allowlist, change the ",
                            "default policy, or restart with --auto-approve. ",
                            "Inspect the effective policy with health_check or get_policy."
                        ),
                        action.key()
                    )));
                }
            }
        };

        match outcome {
            Ok(outcome) => match outcome.action {
                ElicitAction::Accept => {
                    let approved = outcome
                        .content
                        .get("approve")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if approved {
                        Ok(PermissionDecision::Allow)
                    } else {
                        Ok(PermissionDecision::Deny("User declined".into()))
                    }
                }
                ElicitAction::Decline => Ok(PermissionDecision::Deny("User declined".into())),
                ElicitAction::Cancel => Ok(PermissionDecision::Deny("User cancelled".into())),
            },
            Err(e) if e.is_input_required() => Err(e),
            Err(e) => Ok(PermissionDecision::Deny(format!(
                concat!(
                    "Permission request for `{}` failed: {}. The MCP client likely ",
                    "did not advertise the `elicitation` capability. Add `{}` to the ",
                    "policy allowlist, change the default policy, or restart with ",
                    "--auto-approve. Inspect the effective policy with health_check or get_policy."
                ),
                action.key(),
                e,
                action.key()
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn allowlisted_command_passes() {
        let engine = PolicyEngine::default();
        let action = Action::Exec {
            command: "/usr/bin/cargo".into(),
            args: vec!["build".into()],
            cwd: None,
        };
        assert!(engine.check(None, &action).await.unwrap().is_allowed());
    }

    #[tokio::test]
    async fn denylisted_command_blocked() {
        let engine = PolicyEngine::default();
        let action = Action::Exec {
            command: "rm".into(),
            args: vec!["-rf".into(), "/".into()],
            cwd: None,
        };
        let d = engine.check(None, &action).await.unwrap();
        assert!(!d.is_allowed());
        assert!(d.deny_reason().unwrap().contains("denylist"));
    }

    #[tokio::test]
    async fn unknown_command_denied_without_session() {
        let engine = PolicyEngine::default();
        let action = Action::Exec {
            command: "totally-unknown-binary".into(),
            args: vec![],
            cwd: None,
        };
        assert!(!engine.check(None, &action).await.unwrap().is_allowed());
    }

    #[tokio::test]
    async fn auto_approve_overrides_denylist() {
        let cfg = PolicyConfig {
            auto_approve: true,
            ..Default::default()
        };
        let engine = PolicyEngine::new(cfg);
        let action = Action::Exec {
            command: "rm".into(),
            args: vec![],
            cwd: None,
        };
        assert!(engine.check(None, &action).await.unwrap().is_allowed());
    }

    #[tokio::test]
    async fn default_allow_lets_unknown_through() {
        let cfg = PolicyConfig {
            default: DefaultPolicy::Allow,
            ..Default::default()
        };
        let engine = PolicyEngine::new(cfg);
        let action = Action::Exec {
            command: "anything".into(),
            args: vec![],
            cwd: None,
        };
        assert!(engine.check(None, &action).await.unwrap().is_allowed());
    }

    #[tokio::test]
    async fn git_exec_is_not_allowlisted() {
        let engine = PolicyEngine::default();
        let action = Action::Exec {
            command: "git".into(),
            args: vec!["reset".into(), "--hard".into()],
            cwd: None,
        };
        assert!(!engine.check(None, &action).await.unwrap().is_allowed());
    }

    #[test]
    fn action_key_for_exec_is_basename() {
        let a = Action::Exec {
            command: "/usr/local/bin/cargo".into(),
            args: vec![],
            cwd: None,
        };
        assert_eq!(a.key(), "cargo");
    }

    #[test]
    fn action_key_for_git_write_includes_op() {
        let a = Action::GitWrite {
            operation: "commit".into(),
            args: vec![],
        };
        assert_eq!(a.key(), "git:commit");
    }

    #[test]
    fn normalize_exec_key_handles_windows_and_unix() {
        assert_eq!(normalize_exec_key("RM.EXE", true), "rm");
        assert_eq!(
            normalize_exec_key(r"C:\Windows\System32\RM.EXE", true),
            "rm"
        );
        assert_eq!(normalize_exec_key("script.CMD", true), "script");
        assert_eq!(normalize_exec_key("run.Bat", true), "run");
        assert_eq!(normalize_exec_key("tool.COM", true), "tool");
        assert_eq!(normalize_exec_key("/usr/bin/Cargo", false), "Cargo");
        assert_eq!(normalize_exec_key("rm.exe", false), "rm.exe");
    }

    #[tokio::test]
    async fn denial_messages_have_no_double_spaces() {
        let engine = PolicyEngine::default();
        let deny_list = engine
            .check(
                None,
                &Action::Exec {
                    command: "rm".into(),
                    args: vec![],
                    cwd: None,
                },
            )
            .await
            .unwrap();
        assert!(!deny_list.deny_reason().unwrap().contains("  "));

        let elicit_fallback = engine
            .check(
                None,
                &Action::Exec {
                    command: "unknown-tool".into(),
                    args: vec![],
                    cwd: None,
                },
            )
            .await
            .unwrap();
        assert!(!elicit_fallback.deny_reason().unwrap().contains("  "));

        let deny_default = PolicyEngine::new(PolicyConfig {
            default: DefaultPolicy::Deny,
            ..Default::default()
        })
        .check(
            None,
            &Action::Exec {
                command: "unknown-tool".into(),
                args: vec![],
                cwd: None,
            },
        )
        .await
        .unwrap();
        assert!(!deny_default.deny_reason().unwrap().contains("  "));
    }

    #[tokio::test]
    async fn policy_config_builder_helpers_append_and_deduplicate() {
        let cfg = PolicyConfig::default()
            .with_extra_allow(vec!["cargo".into(), "just".into(), "just".into()])
            .with_extra_deny(vec![
                "rm".into(),
                "custom-danger".into(),
                "custom-danger".into(),
            ]);

        assert_eq!(cfg.allowlist.iter().filter(|k| *k == "cargo").count(), 1);
        assert_eq!(cfg.allowlist.iter().filter(|k| *k == "just").count(), 1);
        assert_eq!(cfg.denylist.iter().filter(|k| *k == "rm").count(), 1);
        assert_eq!(
            cfg.denylist
                .iter()
                .filter(|k| *k == "custom-danger")
                .count(),
            1
        );

        let engine = PolicyEngine::new(cfg);
        assert!(
            engine
                .check(
                    None,
                    &Action::Exec {
                        command: "just".into(),
                        args: vec![],
                        cwd: None,
                    },
                )
                .await
                .unwrap()
                .is_allowed()
        );
        assert!(
            !engine
                .check(
                    None,
                    &Action::Exec {
                        command: "custom-danger".into(),
                        args: vec![],
                        cwd: None,
                    },
                )
                .await
                .unwrap()
                .is_allowed()
        );
    }
}
