//! Git read & write tools.
//!
//! Reads (`git_diff`, `git_log`, `git_show`, `git_branch_list`, `git_blame`)
//! never prompt — they're inspection. Writes (`git_add`, `git_commit`,
//! `git_checkout`, `git_reset`, `git_branch_create`, `git_branch_delete`,
//! `git_stash`) route through the [`PolicyEngine`] as [`Action::GitWrite`]
//! so the operator can build fine-grained allowlists per subcommand
//! (e.g. allow `git:add` but elicit on `git:reset`).
//!
//! The implementation shells out to the `git` binary because gix doesn't
//! cover the full porcelain. Refusing to run when `git` isn't on PATH keeps
//! errors crisp.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use crate::command_tools::{MAX_OUTPUT_CAP_BYTES, capture_child};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use turbomcp::prelude::CallToolContext;

use crate::policy::{Action, McpProtocolError, PermissionDecision, PolicyEngine};
use crate::roots::RootResolver;
use turboedit_core::{Error, Result};

const GIT_TIMEOUT_SECS: u64 = 60;

/// Output captured from a single git invocation.
#[derive(Debug, Clone, Serialize)]
pub struct GitOutput {
    pub command: String,
    pub args: Vec<String>,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
    pub success: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitBranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitLogEntry {
    pub hash: String,
    pub short_hash: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

/// Options for `git_diff`.
#[derive(Debug, Clone, Serialize, Deserialize, Default, turbomcp::schemars::JsonSchema)]
#[schemars(crate = "turbomcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct GitDiffOptions {
    /// Limit the diff to specific paths.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Diff staged changes (`git diff --staged`) instead of working tree.
    #[serde(default)]
    pub staged: bool,
    /// Compare against this ref instead of HEAD.
    #[serde(default)]
    pub base: Option<String>,
    /// Number of context lines (default 3).
    #[serde(default)]
    pub context: Option<u32>,
}

/// Options for `git_commit`.
#[derive(Debug, Clone, Serialize, Deserialize, turbomcp::schemars::JsonSchema)]
#[schemars(crate = "turbomcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct GitCommitOptions {
    pub message: String,
    /// Stage all tracked changes first (`git commit -a`).
    #[serde(default)]
    pub all: bool,
    /// Amend the previous commit.
    #[serde(default)]
    pub amend: bool,
    /// Skip pre-commit hooks. Defaults to false; respect hooks unless caller
    /// explicitly opts out.
    #[serde(default)]
    pub no_verify: bool,
}

#[derive(
    Debug,
    Clone,
    Copy,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    Default,
    turbomcp::schemars::JsonSchema,
)]
#[schemars(crate = "turbomcp::schemars")]
#[serde(rename_all = "lowercase")]
pub enum GitResetMode {
    Soft,
    #[default]
    Mixed,
    Hard,
}

/// Options for `git_reset`.
#[derive(Debug, Clone, Serialize, Deserialize, turbomcp::schemars::JsonSchema)]
#[schemars(crate = "turbomcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct GitResetOptions {
    /// Target ref (default: HEAD).
    #[serde(default)]
    pub target: Option<String>,
    /// Reset mode (soft/mixed/hard). Hard resets discard working-tree
    /// changes — ALWAYS gated by the policy.
    #[serde(default)]
    pub mode: GitResetMode,
    /// Optionally limit to specific paths (mode is ignored in this case).
    #[serde(default)]
    pub paths: Vec<String>,
}

#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, turbomcp::schemars::JsonSchema,
)]
#[schemars(crate = "turbomcp::schemars")]
#[serde(rename_all = "lowercase")]
pub enum GitStashAction {
    Push,
    Pop,
    Apply,
    Drop,
    List,
}

#[derive(Debug, Clone, Serialize, Deserialize, turbomcp::schemars::JsonSchema)]
#[schemars(crate = "turbomcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct GitStashOptions {
    pub action: GitStashAction,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub include_untracked: bool,
}

/// Git read & write toolkit. Owns the policy engine for write paths.
#[derive(Clone)]
pub struct GitTools {
    working_dir: PathBuf,
    roots: RootResolver,
    selected_root: Option<String>,
    policy: Arc<PolicyEngine>,
}

impl GitTools {
    pub fn new(working_dir: impl AsRef<Path>, policy: Arc<PolicyEngine>) -> Self {
        Self {
            working_dir: working_dir.as_ref().to_path_buf(),
            roots: RootResolver::single(working_dir),
            selected_root: None,
            policy,
        }
    }

    /// Create git tools sharing a multi-root resolver.
    pub fn with_roots(roots: RootResolver, policy: Arc<PolicyEngine>) -> Self {
        Self {
            working_dir: roots.default_path().to_path_buf(),
            roots,
            selected_root: None,
            policy,
        }
    }

    /// Clone this toolkit with a different default root for subsequent calls.
    pub fn for_root(&self, root: &str) -> Result<Self> {
        let target = self.roots.resolve_root_selector(root)?;
        Ok(Self {
            working_dir: target.path,
            roots: self.roots.clone(),
            selected_root: Some(root.to_string()),
            policy: self.policy.clone(),
        })
    }

    pub fn policy(&self) -> &PolicyEngine {
        &self.policy
    }

    // -------------------- internal helpers --------------------

    async fn run_git(&self, args: &[&str]) -> Result<GitOutput> {
        self.roots.require_processes()?;
        let working_dir = match &self.selected_root {
            Some(root) => self.roots.resolve_root_selector(root)?.path,
            None => self.working_dir.clone(),
        };
        let child = Command::new("git")
            .args(args)
            .current_dir(working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Error::Other(format!("Failed to spawn git: {e}")))?;
        let (status, stdout, stderr, out_cut, err_cut) = capture_child(
            child,
            None,
            MAX_OUTPUT_CAP_BYTES,
            Duration::from_secs(GIT_TIMEOUT_SECS),
        )
        .await?;
        let status = status
            .ok_or_else(|| Error::Other(format!("Git timed out after {GIT_TIMEOUT_SECS}s")))?;
        if out_cut || err_cut {
            return Err(Error::Other(format!(
                "Git output exceeded {MAX_OUTPUT_CAP_BYTES} bytes per stream. Narrow the requested paths or revision range."
            )));
        }

        Ok(GitOutput {
            command: "git".into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            stdout,
            stderr,
            exit_code: status.code(),
            success: status.success(),
        })
    }

    async fn run_git_owned(&self, args: Vec<String>) -> Result<GitOutput> {
        let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.run_git(&refs).await
    }

    fn reject_option_like(value: &str, label: &str) -> Result<()> {
        if value.starts_with('-') {
            return Err(Error::InvalidInput {
                message: format!("{} must be a revision or path, not a git option", label),
            });
        }
        Ok(())
    }

    /// Gate a mutating subcommand through the policy engine.
    async fn check_write(
        &self,
        ctx: Option<&CallToolContext>,
        operation: &str,
        args: &[String],
    ) -> Result<()> {
        self.roots.require_processes()?;
        let action = Action::GitWrite {
            operation: operation.to_string(),
            args: args.to_vec(),
        };
        match self.policy.check(ctx, &action).await {
            Ok(PermissionDecision::Allow) => Ok(()),
            Ok(PermissionDecision::Deny(reason)) => Err(Error::Other(format!(
                "Permission denied for `git {}`: {}",
                operation, reason
            ))),
            Err(e) => Err(Error::External(Box::new(McpProtocolError(e)))),
        }
    }

    // -------------------- read tools --------------------

    /// Generate a unified diff. Read-only — no permission needed.
    pub async fn diff(&self, opts: GitDiffOptions) -> Result<GitOutput> {
        let mut args: Vec<String> = vec!["diff".into()];
        if opts.staged {
            args.push("--staged".into());
        }
        if let Some(c) = opts.context {
            args.push(format!("--unified={}", c));
        }
        if let Some(base) = opts.base {
            Self::reject_option_like(&base, "base")?;
            args.push(base);
        }
        if !opts.paths.is_empty() {
            args.push("--".into());
            args.extend(opts.paths);
        }
        self.run_git_owned(args).await
    }

    /// `git log`. Read-only.
    pub async fn log(
        &self,
        limit: Option<usize>,
        path: Option<String>,
    ) -> Result<Vec<GitLogEntry>> {
        let limit = limit.unwrap_or(20).min(500);
        let mut args: Vec<String> = vec![
            "log".into(),
            format!("-n{}", limit),
            "--pretty=format:%H%x09%h%x09%an%x09%ad%x09%s".into(),
            "--date=iso-strict".into(),
        ];
        if let Some(p) = path {
            args.push("--".into());
            args.push(p);
        }
        let out = self.run_git_owned(args).await?;
        if !out.success {
            return Err(Error::Other(format!(
                "git log failed: {}",
                out.stderr.trim()
            )));
        }
        let entries = out
            .stdout
            .lines()
            .filter(|l| !l.is_empty())
            .filter_map(|line| {
                let mut parts = line.splitn(5, '\t');
                Some(GitLogEntry {
                    hash: parts.next()?.to_string(),
                    short_hash: parts.next()?.to_string(),
                    author: parts.next()?.to_string(),
                    date: parts.next()?.to_string(),
                    subject: parts.next()?.to_string(),
                })
            })
            .collect();
        Ok(entries)
    }

    /// `git show REF`. Read-only.
    pub async fn show(&self, reference: String) -> Result<GitOutput> {
        Self::reject_option_like(&reference, "reference")?;
        self.run_git_owned(vec!["show".into(), reference]).await
    }

    /// List local & remote branches. Read-only.
    pub async fn branch_list(&self) -> Result<Vec<GitBranchInfo>> {
        let out = self
            .run_git(&[
                "branch",
                "-a",
                "--format=%(refname)\t%(refname:short)\t%(HEAD)",
            ])
            .await?;
        if !out.success {
            return Err(Error::Other(format!(
                "git branch failed: {}",
                out.stderr.trim()
            )));
        }
        let mut branches = Vec::new();
        for line in out.stdout.lines() {
            let mut parts = line.splitn(3, '\t');
            let full_ref = parts.next().unwrap_or("").trim();
            let name = parts.next().unwrap_or("").trim().to_string();
            if name.is_empty() {
                continue;
            }
            let head_marker = parts.next().unwrap_or("").trim();
            branches.push(GitBranchInfo {
                is_remote: full_ref.starts_with("refs/remotes/"),
                is_current: head_marker == "*",
                name,
            });
        }
        Ok(branches)
    }

    /// `git blame`. Read-only.
    pub async fn blame(&self, path: String, line: Option<u32>) -> Result<GitOutput> {
        let mut args = vec!["blame".to_string()];
        if let Some(l) = line {
            if l == 0 {
                return Err(Error::InvalidInput {
                    message: "line must be >= 1 (1-indexed)".into(),
                });
            }
            args.push(format!("-L{},{}", l, l));
        }
        args.push("--".into());
        args.push(path);
        self.run_git_owned(args).await
    }

    // -------------------- write tools --------------------

    /// `git add`. Policy-gated.
    pub async fn add(
        &self,
        ctx: Option<&CallToolContext>,
        paths: Vec<String>,
    ) -> Result<GitOutput> {
        if paths.is_empty() {
            return Err(Error::InvalidInput {
                message: "git_add requires at least one path".into(),
            });
        }
        self.check_write(ctx, "add", &paths).await?;
        let mut args = vec!["add".to_string(), "--".to_string()];
        args.extend(paths);
        self.run_git_owned(args).await
    }

    /// `git commit`. Policy-gated.
    pub async fn commit(
        &self,
        ctx: Option<&CallToolContext>,
        opts: GitCommitOptions,
    ) -> Result<GitOutput> {
        if opts.message.trim().is_empty() {
            return Err(Error::InvalidInput {
                message: "commit message must not be empty".into(),
            });
        }
        let mut args = vec!["commit".to_string()];
        if opts.all {
            args.push("-a".into());
        }
        if opts.amend {
            args.push("--amend".into());
        }
        if opts.no_verify {
            args.push("--no-verify".into());
        }
        args.push("-m".into());
        args.push(opts.message.clone());
        self.check_write(ctx, "commit", &args[1..]).await?;
        self.run_git_owned(args).await
    }

    /// `git checkout`. Policy-gated. With `create`, also creates the branch.
    pub async fn checkout(
        &self,
        ctx: Option<&CallToolContext>,
        target: String,
        create: bool,
    ) -> Result<GitOutput> {
        Self::reject_option_like(&target, "checkout target")?;
        let mut args = vec!["checkout".to_string()];
        if create {
            args.push("-b".into());
        }
        args.push(target);
        self.check_write(ctx, "checkout", &args[1..]).await?;
        self.run_git_owned(args).await
    }

    /// `git reset`. Policy-gated. Hard resets discard work — be sure.
    pub async fn reset(
        &self,
        ctx: Option<&CallToolContext>,
        opts: GitResetOptions,
    ) -> Result<GitOutput> {
        let mut args = vec!["reset".to_string()];
        if let Some(target) = &opts.target {
            Self::reject_option_like(target, "reset target")?;
        }
        if opts.paths.is_empty() {
            match opts.mode {
                GitResetMode::Soft => args.push("--soft".into()),
                GitResetMode::Mixed => args.push("--mixed".into()),
                GitResetMode::Hard => args.push("--hard".into()),
            }
            args.push(opts.target.unwrap_or_else(|| "HEAD".into()));
        } else {
            // Path-mode reset: ignores mode flag (it's always mixed semantics).
            args.push(opts.target.unwrap_or_else(|| "HEAD".into()));
            args.push("--".into());
            args.extend(opts.paths);
        }
        self.check_write(ctx, "reset", &args[1..]).await?;
        self.run_git_owned(args).await
    }

    /// Create a branch. Policy-gated.
    pub async fn branch_create(
        &self,
        ctx: Option<&CallToolContext>,
        name: String,
        start_point: Option<String>,
    ) -> Result<GitOutput> {
        Self::reject_option_like(&name, "branch name")?;
        if let Some(sp) = &start_point {
            Self::reject_option_like(sp, "start point")?;
        }
        let mut args = vec!["branch".to_string(), name];
        if let Some(sp) = start_point {
            args.push(sp);
        }
        self.check_write(ctx, "branch", &args[1..]).await?;
        self.run_git_owned(args).await
    }

    /// Delete a branch. Policy-gated; force-delete uses `-D`.
    pub async fn branch_delete(
        &self,
        ctx: Option<&CallToolContext>,
        name: String,
        force: bool,
    ) -> Result<GitOutput> {
        Self::reject_option_like(&name, "branch name")?;
        let flag = if force { "-D" } else { "-d" };
        let args = vec!["branch".to_string(), flag.into(), name];
        self.check_write(ctx, "branch", &args[1..]).await?;
        self.run_git_owned(args).await
    }

    /// `git stash` (push/pop/apply/drop/list). Policy-gated except for `list`.
    pub async fn stash(
        &self,
        ctx: Option<&CallToolContext>,
        opts: GitStashOptions,
    ) -> Result<GitOutput> {
        let mut args = vec!["stash".to_string()];
        match opts.action {
            GitStashAction::Push => {
                args.push("push".into());
                if opts.include_untracked {
                    args.push("-u".into());
                }
                if let Some(m) = opts.message {
                    args.push("-m".into());
                    args.push(m);
                }
            }
            GitStashAction::Pop => args.push("pop".into()),
            GitStashAction::Apply => args.push("apply".into()),
            GitStashAction::Drop => args.push("drop".into()),
            GitStashAction::List => args.push("list".into()),
        }
        if !matches!(opts.action, GitStashAction::List) {
            self.check_write(ctx, "stash", &args[1..]).await?;
        }
        self.run_git_owned(args).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{DefaultPolicy, PolicyConfig};
    use std::sync::Arc;
    use tempfile::TempDir;

    async fn init_repo() -> (TempDir, GitTools) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = PolicyConfig {
            default: DefaultPolicy::Allow,
            ..Default::default()
        };
        let policy = Arc::new(PolicyEngine::new(cfg));
        let tools = GitTools::new(dir.path(), policy);
        // init repo
        let _ = tools.run_git(&["init", "-q"]).await.unwrap();
        let _ = tools
            .run_git(&["config", "user.email", "test@test"])
            .await
            .unwrap();
        let _ = tools
            .run_git(&["config", "user.name", "Test"])
            .await
            .unwrap();
        let _ = tools.run_git(&["config", "commit.gpgsign", "false"]).await;
        std::fs::write(dir.path().join("a.txt"), "hello\n").unwrap();
        let _ = tools.run_git(&["add", "."]).await.unwrap();
        let _ = tools
            .run_git(&["commit", "-q", "-m", "init"])
            .await
            .unwrap();
        (dir, tools)
    }

    fn skip_if_no_git() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|o| !o.status.success())
            .unwrap_or(true)
    }

    #[tokio::test]
    async fn log_returns_initial_commit() {
        if skip_if_no_git() {
            return;
        }
        let (_d, tools) = init_repo().await;
        let entries = tools.log(Some(10), None).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].subject, "init");
    }

    #[tokio::test]
    async fn branch_list_after_init() {
        if skip_if_no_git() {
            return;
        }
        let (_d, tools) = init_repo().await;
        let branches = tools.branch_list().await.unwrap();
        assert!(branches.iter().any(|b| b.is_current));
    }

    #[tokio::test]
    async fn diff_works_after_modification() {
        if skip_if_no_git() {
            return;
        }
        let (d, tools) = init_repo().await;
        std::fs::write(d.path().join("a.txt"), "hello world\n").unwrap();
        let out = tools.diff(GitDiffOptions::default()).await.unwrap();
        assert!(out.success);
        assert!(out.stdout.contains("hello world"));
    }

    #[tokio::test]
    async fn add_then_commit() {
        if skip_if_no_git() {
            return;
        }
        let (d, tools) = init_repo().await;
        std::fs::write(d.path().join("b.txt"), "second\n").unwrap();
        tools.add(None, vec!["b.txt".into()]).await.unwrap();
        let out = tools
            .commit(
                None,
                GitCommitOptions {
                    message: "add b".into(),
                    all: false,
                    amend: false,
                    no_verify: true,
                },
            )
            .await
            .unwrap();
        assert!(out.success, "commit stderr: {}", out.stderr);
        let entries = tools.log(Some(10), None).await.unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].subject, "add b");
    }

    #[tokio::test]
    async fn write_denied_when_policy_denies() {
        if skip_if_no_git() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let cfg = PolicyConfig {
            default: DefaultPolicy::Deny,
            ..Default::default()
        };
        let policy = Arc::new(PolicyEngine::new(cfg));
        let tools = GitTools::new(dir.path(), policy);
        let _ = tools.run_git(&["init", "-q"]).await.unwrap();
        let err = tools.add(None, vec!["x".into()]).await.unwrap_err();
        assert!(err.to_string().contains("Permission denied"));
    }

    #[tokio::test]
    async fn read_only_refs_reject_option_like_values() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = PolicyConfig {
            default: DefaultPolicy::Allow,
            ..Default::default()
        };
        let tools = GitTools::new(dir.path(), Arc::new(PolicyEngine::new(cfg)));

        let err = tools.show("--output=leak".into()).await.unwrap_err();
        assert!(err.to_string().contains("not a git option"));

        let err = tools
            .diff(GitDiffOptions {
                base: Some("--output=leak".into()),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not a git option"));
    }

    #[tokio::test]
    async fn selected_git_directory_status_and_branch_ranges() {
        if skip_if_no_git() {
            return;
        }
        let (dir, tools) = init_repo().await;
        assert!(
            tools
                .run_git(&["branch", "baseline"])
                .await
                .unwrap()
                .success
        );
        std::fs::write(dir.path().join(".gitignore"), "target/\n").unwrap();
        assert!(tools.run_git(&["add", ".gitignore"]).await.unwrap().success);
        std::fs::write(dir.path().join("a.txt"), "changed\n").unwrap();
        std::fs::write(dir.path().join(".gitattributes"), "* text=auto\n").unwrap();
        let files = crate::FileTools::ephemeral(dir.path());
        let status = files.git_status_for_root(Some(".")).await.unwrap();
        assert!(status.added.iter().any(|p| p == ".gitignore"), "{status:?}");
        assert!(status.modified.iter().any(|p| p == "a.txt"));
        assert!(status.untracked.iter().any(|p| p == ".gitattributes"));
        assert!(
            tools
                .run_git(&["commit", "-qm", "ignore"])
                .await
                .unwrap()
                .success
        );
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        for selector in [".", dir.path().to_str().unwrap(), nested.to_str().unwrap()] {
            let selected = tools.for_root(selector).unwrap();
            assert_eq!(
                selected.working_dir,
                if selector == "." {
                    dir.path().canonicalize().unwrap()
                } else {
                    Path::new(selector).canonicalize().unwrap()
                }
            );
            let out = selected
                .diff(GitDiffOptions {
                    base: Some("baseline..HEAD".into()),
                    ..Default::default()
                })
                .await
                .unwrap();
            assert!(out.success && out.stdout.contains(".gitignore"), "{out:?}");
        }
    }

    #[tokio::test]
    async fn branch_list_identifies_non_origin_remotes() {
        if skip_if_no_git() {
            return;
        }
        let (_d, tools) = init_repo().await;
        assert!(
            tools
                .run_git(&["update-ref", "refs/remotes/upstream/main", "HEAD"])
                .await
                .unwrap()
                .success
        );
        assert!(
            tools
                .run_git(&["update-ref", "refs/remotes/fork/feature", "HEAD"])
                .await
                .unwrap()
                .success
        );
        let branches = tools.branch_list().await.unwrap();
        let upstream = branches
            .iter()
            .find(|b| b.name == "upstream/main")
            .expect("upstream/main should be listed");
        assert!(upstream.is_remote);
        assert!(!upstream.is_current);

        let fork = branches
            .iter()
            .find(|b| b.name == "fork/feature")
            .expect("fork/feature should be listed");
        assert!(fork.is_remote);

        let local = branches
            .iter()
            .find(|b| b.is_current)
            .expect("current local branch should be listed");
        assert!(!local.is_remote);
    }

    #[tokio::test]
    async fn blame_rejects_line_zero() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = PolicyConfig {
            default: DefaultPolicy::Allow,
            ..Default::default()
        };
        let tools = GitTools::new(dir.path(), Arc::new(PolicyEngine::new(cfg)));
        let err = tools.blame("a.txt".into(), Some(0)).await.unwrap_err();
        assert!(err.to_string().contains("line must be >= 1 (1-indexed)"));
    }

    #[tokio::test]
    async fn commit_rejects_empty_or_whitespace_message() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = PolicyConfig {
            default: DefaultPolicy::Allow,
            ..Default::default()
        };
        let tools = GitTools::new(dir.path(), Arc::new(PolicyEngine::new(cfg)));
        for msg in ["", "   \n\t "] {
            let err = tools
                .commit(
                    None,
                    GitCommitOptions {
                        message: msg.into(),
                        all: false,
                        amend: false,
                        no_verify: false,
                    },
                )
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("commit message must not be empty"),
                "unexpected error for {msg:?}: {err}"
            );
        }
    }

    #[test]
    fn git_option_types_generate_json_schemas() {
        use turbomcp::schemars::schema_for;
        let schemas = [
            serde_json::to_value(schema_for!(GitDiffOptions)).unwrap(),
            serde_json::to_value(schema_for!(GitCommitOptions)).unwrap(),
            serde_json::to_value(schema_for!(GitResetMode)).unwrap(),
            serde_json::to_value(schema_for!(GitResetOptions)).unwrap(),
            serde_json::to_value(schema_for!(GitStashAction)).unwrap(),
            serde_json::to_value(schema_for!(GitStashOptions)).unwrap(),
        ];
        for schema in schemas {
            assert!(schema.is_object(), "schema must be an object: {schema}");
        }
    }
}
