//! Process execution and environment introspection tools.
//!
//! All command spawning routes through [`crate::policy::PolicyEngine`] so an
//! LLM-driven server cannot run arbitrary processes without operator
//! approval. The default policy allows common local build and inspection
//! tools, and elicits user permission for everything else.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::timeout;
use turbomcp::prelude::CallToolContext;

use crate::policy::{Action, McpProtocolError, PermissionDecision, PolicyEngine};
use turboedit_core::{Error, Result};

/// Maximum bytes captured from stdout/stderr per stream.
/// Larger output is truncated and a `truncated: true` flag is reported.
pub const DEFAULT_OUTPUT_CAP_BYTES: usize = 1024 * 1024; // 1 MiB

/// Hard upper bound for captured stdout/stderr per stream.
pub const MAX_OUTPUT_CAP_BYTES: usize = 10 * 1024 * 1024; // 10 MiB

/// Default exec timeout if the caller doesn't specify one.
pub const DEFAULT_EXEC_TIMEOUT_SECS: u64 = 300;

/// Hard upper bound on exec timeout (10 minutes).
pub const MAX_EXEC_TIMEOUT_SECS: u64 = 600;

/// Options accepted by [`CommandTools::exec`].
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ExecOptions {
    /// Working directory for the child process. Resolved relative to the
    /// server's working_dir; absolute paths must already lie inside it.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Extra environment variables. The child inherits the parent's env and
    /// these merge on top.
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Optional stdin payload. When `None`, stdin is closed.
    #[serde(default)]
    pub stdin: Option<String>,
    /// Wall-clock timeout in seconds. Caps at [`MAX_EXEC_TIMEOUT_SECS`].
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Maximum bytes to capture from each of stdout/stderr.
    #[serde(default)]
    pub output_cap_bytes: Option<usize>,
}

/// Result of a single command execution.
#[derive(Debug, Clone, Serialize)]
pub struct ExecResult {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub duration_ms: u64,
    pub timed_out: bool,
}

/// Information about a binary located via PATH lookup.
#[derive(Debug, Clone, Serialize)]
pub struct WhichResult {
    pub command: String,
    pub path: Option<String>,
    pub found: bool,
}

/// Read-only snapshot of the host environment, useful when the model needs
/// to reason about toolchain availability.
#[derive(Debug, Clone, Serialize)]
pub struct EnvInfo {
    pub os: String,
    pub family: String,
    pub arch: String,
    pub shell: Option<String>,
    pub home: Option<String>,
    pub user: Option<String>,
    pub working_dir: String,
    pub path_entries: Vec<String>,
    pub toolchains: HashMap<String, String>,
    pub env_vars: HashMap<String, String>,
}

/// Command-execution / environment-introspection toolkit. Owns the
/// [`PolicyEngine`] so every spawn passes through it.
#[derive(Clone)]
pub struct CommandTools {
    working_dir: PathBuf,
    policy: Arc<PolicyEngine>,
}

impl CommandTools {
    pub fn new(working_dir: impl AsRef<Path>, policy: Arc<PolicyEngine>) -> Self {
        Self {
            working_dir: working_dir.as_ref().to_path_buf(),
            policy,
        }
    }

    pub fn policy(&self) -> &PolicyEngine {
        &self.policy
    }

    /// Resolve `cwd` against the server's working_dir. Refuses paths that
    /// escape the working_dir to keep the policy/sandbox honest.
    fn resolve_cwd(&self, cwd: Option<&str>) -> Result<PathBuf> {
        let candidate = match cwd {
            None | Some("") | Some(".") => self.working_dir.clone(),
            Some(p) => {
                let raw = PathBuf::from(p);
                if raw.is_absolute() {
                    raw
                } else {
                    self.working_dir.join(raw)
                }
            }
        };
        let canonical = candidate.canonicalize().map_err(|e| {
            Error::Other(format!("Cannot use cwd `{}`: {}", candidate.display(), e))
        })?;
        let root = self
            .working_dir
            .canonicalize()
            .unwrap_or_else(|_| self.working_dir.clone());
        if !canonical.starts_with(&root) {
            return Err(Error::path_traversal(canonical));
        }
        Ok(canonical)
    }

    /// Spawn a process under the policy. `ctx` is the optional MCP request
    /// context — when present, the policy may elicit user approval; when
    /// absent (CLI / test), the policy decides from static rules only.
    pub async fn exec(
        &self,
        ctx: Option<&CallToolContext>,
        command: String,
        args: Vec<String>,
        opts: ExecOptions,
    ) -> Result<ExecResult> {
        let cwd_str = opts.cwd.clone();
        let resolved_cwd = self.resolve_cwd(cwd_str.as_deref())?;

        let action = Action::Exec {
            command: command.clone(),
            args: args.clone(),
            cwd: Some(resolved_cwd.display().to_string()),
        };
        match self.policy.check(ctx, &action).await {
            Ok(PermissionDecision::Allow) => {}
            Ok(PermissionDecision::Deny(reason)) => {
                return Err(Error::Other(format!("Permission denied: {}", reason)));
            }
            Err(e) => {
                return Err(Error::External(Box::new(McpProtocolError(e))));
            }
        }

        let timeout_secs = opts
            .timeout_secs
            .unwrap_or(DEFAULT_EXEC_TIMEOUT_SECS)
            .min(MAX_EXEC_TIMEOUT_SECS);
        let cap = opts
            .output_cap_bytes
            .unwrap_or(DEFAULT_OUTPUT_CAP_BYTES)
            .min(MAX_OUTPUT_CAP_BYTES);

        let mut cmd = Command::new(&command);
        cmd.args(&args)
            .current_dir(&resolved_cwd)
            .stdin(if opts.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }

        let started = Instant::now();
        let mut child = cmd
            .spawn()
            .map_err(|e| Error::Other(format!("Failed to spawn `{}`: {}", command, e)))?;

        if let Some(stdin_data) = opts.stdin
            && let Some(mut stdin) = child.stdin.take()
        {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(stdin_data.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }

        let stdout_handle = child.stdout.take();
        let stderr_handle = child.stderr.take();
        let stdout_task = tokio::spawn(async move { read_capped(stdout_handle, cap).await });
        let stderr_task = tokio::spawn(async move { read_capped(stderr_handle, cap).await });

        let wait_fut = child.wait();
        let (status_res, timed_out) =
            match timeout(Duration::from_secs(timeout_secs), wait_fut).await {
                Ok(Ok(status)) => (Some(status), false),
                Ok(Err(e)) => {
                    return Err(Error::Other(format!(
                        "Failed to wait on `{}`: {}",
                        command, e
                    )));
                }
                Err(_) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    (None, true)
                }
            };

        let (stdout, stdout_truncated) =
            stdout_task.await.unwrap_or_else(|_| (String::new(), false));
        let (stderr, stderr_truncated) =
            stderr_task.await.unwrap_or_else(|_| (String::new(), false));

        let (exit_code, signal) = match status_res {
            Some(s) => {
                let code = s.code();
                #[cfg(unix)]
                let signal = {
                    use std::os::unix::process::ExitStatusExt;
                    s.signal()
                };
                #[cfg(not(unix))]
                let signal: Option<i32> = None;
                (code, signal)
            }
            None => (None, None),
        };

        Ok(ExecResult {
            command,
            args,
            cwd: resolved_cwd.display().to_string(),
            exit_code,
            signal,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            duration_ms: started.elapsed().as_millis() as u64,
            timed_out,
        })
    }

    /// PATH lookup. No permission needed — read-only.
    pub fn which(&self, command: &str) -> WhichResult {
        let path = locate_in_path(command);
        WhichResult {
            command: command.to_string(),
            found: path.is_some(),
            path: path.map(|p| p.display().to_string()),
        }
    }

    /// Snapshot the host environment. No permission needed — read-only.
    /// Returns toolchain versions for binaries that respond to `--version`.
    pub async fn env_info(&self) -> EnvInfo {
        let toolchains = collect_toolchain_versions().await;
        EnvInfo {
            os: std::env::consts::OS.to_string(),
            family: std::env::consts::FAMILY.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            shell: std::env::var("SHELL").ok(),
            home: std::env::var("HOME")
                .ok()
                .or_else(|| std::env::var("USERPROFILE").ok()),
            user: std::env::var("USER")
                .ok()
                .or_else(|| std::env::var("USERNAME").ok()),
            working_dir: self.working_dir.display().to_string(),
            path_entries: std::env::var_os("PATH")
                .map(|p| {
                    std::env::split_paths(&p)
                        .map(|e| e.display().to_string())
                        .collect()
                })
                .unwrap_or_default(),
            toolchains,
            env_vars: safe_env_subset(),
        }
    }
}

async fn read_capped(
    stream: Option<impl AsyncReadExt + Unpin + Send + 'static>,
    cap: usize,
) -> (String, bool) {
    let Some(mut s) = stream else {
        return (String::new(), false);
    };
    let mut buf = Vec::with_capacity(8192);
    let mut chunk = [0u8; 8192];
    let mut truncated = false;
    loop {
        match s.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() + n > cap {
                    let take = cap.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                    truncated = true;
                    // Drain the rest so the child doesn't block on a full pipe.
                    while let Ok(n) = s.read(&mut chunk).await {
                        if n == 0 {
                            break;
                        }
                    }
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(_) => break,
        }
    }
    (String::from_utf8_lossy(&buf).into_owned(), truncated)
}

fn locate_in_path(command: &str) -> Option<PathBuf> {
    if command.contains('/') || command.contains('\\') {
        let p = PathBuf::from(command);
        return is_executable(&p).then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(command);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        for ext in ["exe", "bat", "cmd"] {
            let cand = candidate.with_extension(ext);
            if is_executable(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

/// Run common toolchain version checks. Failures are silently dropped — a
/// missing rustc just means `rustc` isn't in the toolchains map.
async fn collect_toolchain_versions() -> HashMap<String, String> {
    let candidates = [
        ("rustc", &["--version"][..]),
        ("cargo", &["--version"]),
        ("node", &["--version"]),
        ("npm", &["--version"]),
        ("pnpm", &["--version"]),
        ("python", &["--version"]),
        ("python3", &["--version"]),
        ("go", &["version"]),
        ("git", &["--version"]),
        ("docker", &["--version"]),
    ];
    let mut out = HashMap::new();
    for (bin, args) in candidates {
        if locate_in_path(bin).is_none() {
            continue;
        }
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            Command::new(bin)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .output(),
        )
        .await;
        if let Ok(Ok(o)) = result
            && o.status.success()
        {
            let line = String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            if !line.is_empty() {
                out.insert(bin.to_string(), line);
            }
        }
    }
    out
}

/// Return a curated subset of env vars that's useful to LLMs without leaking
/// secrets. We never include anything matching common secret-name patterns.
fn safe_env_subset() -> HashMap<String, String> {
    const SAFE_KEYS: &[&str] = &[
        "PATH",
        "SHELL",
        "TERM",
        "LANG",
        "LC_ALL",
        "TZ",
        "EDITOR",
        "PAGER",
        "RUSTUP_HOME",
        "CARGO_HOME",
        "GOPATH",
        "GOROOT",
        "VIRTUAL_ENV",
        "CONDA_DEFAULT_ENV",
        "NODE_ENV",
        "CI",
    ];
    let mut out = HashMap::new();
    for k in SAFE_KEYS {
        if let Ok(v) = std::env::var(k) {
            out.insert((*k).to_string(), v);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{DefaultPolicy, PolicyConfig, PolicyEngine};

    fn tools(temp: &Path) -> CommandTools {
        let cfg = PolicyConfig {
            default: DefaultPolicy::Allow, // tests don't have a session
            ..Default::default()
        };
        CommandTools::new(temp, Arc::new(PolicyEngine::new(cfg)))
    }

    #[tokio::test]
    async fn exec_echo_runs() {
        let dir = tempfile::tempdir().unwrap();
        let t = tools(dir.path());
        let cmd = if cfg!(windows) { "cmd" } else { "echo" };
        let args = if cfg!(windows) {
            vec!["/C".into(), "echo hi".into()]
        } else {
            vec!["hi".into()]
        };
        let r = t
            .exec(None, cmd.into(), args, ExecOptions::default())
            .await
            .unwrap();
        assert_eq!(r.exit_code, Some(0));
        assert!(r.stdout.contains("hi"));
        assert!(!r.timed_out);
    }

    #[tokio::test]
    async fn exec_denied_command_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = PolicyConfig {
            default: DefaultPolicy::Deny, // no fallback to elicit
            ..Default::default()
        };
        let t = CommandTools::new(dir.path(), Arc::new(PolicyEngine::new(cfg)));
        let err = t
            .exec(None, "rm".into(), vec![], ExecOptions::default())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Permission denied"));
    }

    #[tokio::test]
    async fn exec_timeout_kills_child() {
        let dir = tempfile::tempdir().unwrap();
        let t = tools(dir.path());
        if cfg!(windows) {
            return; // skip — `sleep` not portable
        }
        let start = Instant::now();
        let r = t
            .exec(
                None,
                "sleep".into(),
                vec!["10".into()],
                ExecOptions {
                    timeout_secs: Some(1),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(r.timed_out);
        assert!(r.exit_code.is_none());
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "timed-out child was not killed promptly"
        );
    }

    #[tokio::test]
    async fn cwd_outside_working_dir_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let t = tools(dir.path());
        let outside = if cfg!(windows) { "C:\\" } else { "/" };
        let err = t
            .exec(
                None,
                "echo".into(),
                vec![],
                ExecOptions {
                    cwd: Some(outside.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Path traversal") || msg.contains("Cannot use cwd"));
    }

    #[tokio::test]
    async fn which_finds_common_binary() {
        let dir = tempfile::tempdir().unwrap();
        let t = tools(dir.path());
        let target = if cfg!(windows) { "cmd" } else { "sh" };
        let r = t.which(target);
        assert!(r.found, "{} should be in PATH", target);
        assert!(r.path.is_some());
    }

    #[tokio::test]
    async fn env_info_populates_basics() {
        let dir = tempfile::tempdir().unwrap();
        let t = tools(dir.path());
        let info = t.env_info().await;
        assert!(!info.os.is_empty());
        assert!(!info.arch.is_empty());
        assert_eq!(info.working_dir, dir.path().display().to_string());
    }
}
