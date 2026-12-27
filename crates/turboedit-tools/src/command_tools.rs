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
use crate::roots::RootResolver;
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
#[derive(Debug, Clone, Serialize, Default, turbomcp::schemars::JsonSchema)]
#[schemars(crate = "turbomcp::schemars")]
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
    /// Wall-clock timeout in seconds (default 300, capped at 600).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Maximum bytes to capture from each of stdout/stderr (default 1 MiB,
    /// capped at 10 MiB). Output beyond the cap is truncated and flagged.
    #[serde(default)]
    pub output_cap_bytes: Option<usize>,
}

impl<'de> Deserialize<'de> for ExecOptions {
    /// Accept both a regular JSON object and a JSON-encoded string. Some MCP
    /// clients stringify object-valued arguments in transit; supporting both
    /// shapes keeps the tool usable without weakening the advertised schema.
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error as _;

        let value = serde_json::Value::deserialize(deserializer)?;
        let value = match value {
            serde_json::Value::String(json) => {
                serde_json::from_str(&json).map_err(D::Error::custom)?
            }
            other => other,
        };
        let fields: ExecOptionsFields = serde_json::from_value(value).map_err(D::Error::custom)?;
        Ok(fields.into())
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ExecOptionsFields {
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    stdin: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    output_cap_bytes: Option<usize>,
}

impl From<ExecOptionsFields> for ExecOptions {
    fn from(fields: ExecOptionsFields) -> Self {
        Self {
            cwd: fields.cwd,
            env: fields.env,
            stdin: fields.stdin,
            timeout_secs: fields.timeout_secs,
            output_cap_bytes: fields.output_cap_bytes,
        }
    }
}

/// MCP-facing wrapper for [`ExecOptions`]. The advertised schema accepts a
/// normal options object or a JSON-encoded string, because some clients
/// stringify object-valued tool arguments in transit.
#[derive(Debug, Clone, Serialize, turbomcp::schemars::JsonSchema)]
#[schemars(crate = "turbomcp::schemars")]
#[serde(untagged)]
pub enum ExecOptionsArg {
    Object(ExecOptions),
    Json(String),
}

impl ExecOptionsArg {
    pub fn into_options(self) -> std::result::Result<ExecOptions, serde_json::Error> {
        match self {
            Self::Object(options) => Ok(options),
            Self::Json(json) => serde_json::from_str(&json),
        }
    }
}

impl<'de> Deserialize<'de> for ExecOptionsArg {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error as _;

        let value = serde_json::Value::deserialize(deserializer)?;
        serde_json::from_value::<ExecOptions>(value)
            .map(Self::Object)
            .map_err(D::Error::custom)
    }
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
    roots: RootResolver,
    policy: Arc<PolicyEngine>,
}

impl CommandTools {
    pub fn new(working_dir: impl AsRef<Path>, policy: Arc<PolicyEngine>) -> Self {
        Self {
            working_dir: working_dir.as_ref().to_path_buf(),
            roots: RootResolver::single(working_dir),
            policy,
        }
    }

    /// Create command tools sharing a multi-root resolver.
    pub fn with_roots(roots: RootResolver, policy: Arc<PolicyEngine>) -> Self {
        Self {
            working_dir: roots.default_path().to_path_buf(),
            roots,
            policy,
        }
    }

    pub fn policy(&self) -> &PolicyEngine {
        &self.policy
    }

    /// Resolve `cwd` against the selected root. Refuses paths that escape the
    /// configured roots to keep the policy/sandbox honest.
    fn resolve_cwd(&self, cwd: Option<&str>) -> Result<PathBuf> {
        let candidate = match cwd {
            None | Some("") => self.working_dir.clone(),
            Some(path) => self.roots.resolve(path)?.path,
        };
        if !candidate.is_dir() {
            return Err(Error::Other(format!(
                "Cannot use cwd `{}`: not an accessible directory",
                candidate.display()
            )));
        }
        Ok(candidate)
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
        self.roots.require_processes()?;
        if opts.timeout_secs == Some(0) {
            return Err(Error::InvalidInput {
                message: "timeout_secs must be >= 1".into(),
            });
        }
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
        let child = cmd
            .spawn()
            .map_err(|e| Error::Other(format!("Failed to spawn `{command}`: {e}")))?;
        let (status_res, stdout, stderr, stdout_truncated, stderr_truncated) =
            capture_child(child, opts.stdin, cap, Duration::from_secs(timeout_secs)).await?;
        let timed_out = status_res.is_none();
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
        let toolchains = if self.roots.permits_processes() {
            collect_toolchain_versions().await
        } else {
            HashMap::new()
        };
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

/// Include all pipe I/O in the deadline, even when a descendant inherits
/// a pipe and the immediate child exits. Dropping the futures closes the pipes.
pub(crate) async fn capture_child(
    mut child: tokio::process::Child,
    input: Option<String>,
    cap: usize,
    deadline: Duration,
) -> Result<(Option<std::process::ExitStatus>, String, String, bool, bool)> {
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let io = async {
        let write = async move {
            use tokio::io::AsyncWriteExt;
            if let (Some(mut pipe), Some(data)) = (stdin, input) {
                let _ = pipe.write_all(data.as_bytes()).await;
            }
        };
        let (status, _, out_result, err_result) = tokio::join!(
            child.wait(),
            write,
            read_capped(stdout, cap, &mut out),
            read_capped(stderr, cap, &mut err)
        );
        out_result?;
        err_result?;
        status.map_err(Error::io)
    };
    let status = match timeout(deadline, io).await {
        Ok(status) => Some(status?),
        Err(_) => {
            let _ = child.kill().await;
            None
        }
    };
    let truncated_out = out.len() > cap;
    let truncated_err = err.len() > cap;
    out.truncate(cap);
    err.truncate(cap);
    Ok((
        status,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
        truncated_out,
        truncated_err,
    ))
}

async fn read_capped(
    stream: Option<impl AsyncReadExt + Unpin>,
    cap: usize,
    buf: &mut Vec<u8>,
) -> Result<()> {
    if let Some(mut stream) = stream {
        // Keep one extra byte to distinguish exact fits from truncation.
        (&mut stream)
            .take(cap as u64 + 1)
            .read_to_end(buf)
            .await
            .map_err(Error::io)?;
        tokio::io::copy(&mut stream, &mut tokio::io::sink())
            .await
            .map_err(Error::io)?;
    }
    Ok(())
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

/// Run common toolchain version checks concurrently. Failures are silently
/// dropped — a missing rustc just means `rustc` isn't in the toolchains map.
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
    let mut set = tokio::task::JoinSet::new();
    for (bin, args) in candidates {
        if locate_in_path(bin).is_none() {
            continue;
        }
        set.spawn(async move {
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
                    return Some((bin.to_string(), line));
                }
            }
            None
        });
    }
    let mut out = HashMap::new();
    while let Some(res) = set.join_next().await {
        if let Ok(Some((bin, version))) = res {
            out.insert(bin, version);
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

    #[cfg(unix)]
    #[tokio::test]
    async fn exec_drains_stdout_while_writing_stdin() {
        if locate_in_path("python3").is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let t = tools(dir.path());
        let script = concat!(
            "import sys\n",
            "sys.stdout.write('x' * (2 * 1024 * 1024))\n",
            "sys.stdout.flush()\n",
            "sys.stdin.read()\n",
        );
        let result = t
            .exec(
                None,
                "python3".into(),
                vec!["-c".into(), script.into()],
                ExecOptions {
                    stdin: Some("y".repeat(2 * 1024 * 1024)),
                    timeout_secs: Some(15),
                    output_cap_bytes: Some(1024),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert!(!result.timed_out, "stdin/stdout pipes deadlocked");
        assert_eq!(result.exit_code, Some(0));
        assert!(result.stdout_truncated);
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

    #[test]
    fn exec_options_accept_stringified_json() {
        let options: ExecOptions =
            serde_json::from_value(serde_json::json!("{\"timeout_secs\": 1}")).unwrap();
        assert_eq!(options.timeout_secs, Some(1));
    }

    #[test]
    fn exec_options_arg_accepts_stringified_json() {
        let arg: ExecOptionsArg =
            serde_json::from_value(serde_json::json!("{\"timeout_secs\": 1}")).unwrap();
        assert_eq!(arg.into_options().unwrap().timeout_secs, Some(1));
    }

    #[test]
    fn exec_options_unknown_key_error_lists_valid_keys() {
        let error = serde_json::from_value::<ExecOptions>(serde_json::json!({"timeotu_secs": 2}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("timeotu_secs"));
        assert!(error.contains("timeout_secs"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deadline_includes_inherited_pipes() {
        let child = Command::new("sh")
            .args(["-c", "printf ready; sleep 3 &"])
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let start = Instant::now();
        let (status, out, ..) = capture_child(child, None, 32, Duration::from_millis(500))
            .await
            .unwrap();
        assert!(status.is_none());
        assert_eq!(out, "ready");
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn exec_rejects_zero_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let t = tools(dir.path());
        let err = t
            .exec(
                None,
                "echo".into(),
                vec!["hi".into()],
                ExecOptions {
                    timeout_secs: Some(0),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timeout_secs must be >= 1"));
    }

    #[tokio::test]
    async fn env_info_collects_toolchains_concurrently() {
        let dir = tempfile::tempdir().unwrap();
        let t = tools(dir.path());
        let start = Instant::now();
        let info = t.env_info().await;
        assert!(!info.toolchains.is_empty() || locate_in_path("rustc").is_none());
        if locate_in_path("rustc").is_some() {
            assert!(info.toolchains.contains_key("rustc"));
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "concurrent toolchain probes took too long: {:?}",
            start.elapsed()
        );
    }
}
