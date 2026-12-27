//! CLI dispatcher.
//!
//! Two modes:
//!
//! 1. `turboedit serve …` — run as an MCP server (the original entry point).
//! 2. `turboedit <subcommand> …` — call any tool directly without an MCP
//!    client. Output is JSON on stdout (jq-friendly) or pretty when
//!    `--format pretty` is set.
//!
//! The CLI reuses [`turboedit_tools::McpTools`] for in-process dispatch — the
//! exact same code path that runs under the MCP server, so semantics stay in
//! sync.

use std::path::PathBuf;
use std::process::ExitCode;

use crate::profiles::{self, McpCommand, ProfileCommand};
use clap::{Args, Parser, Subcommand, ValueEnum};
use turboedit_tools::{
    AccessMode, BulkOperationOptions, ExecOptions, FileTools, FileToolsConfig,
    FindAndReplaceOptions, GitCommitOptions, GitDiffOptions, GitResetMode, GitResetOptions,
    GitStashAction, GitStashOptions, ListFilesOptions, McpTools, NamedRoot, PolicyConfig,
    ProtocolResult, RootResolver,
};

/// Top-level CLI entry point.
#[derive(Parser, Debug)]
#[command(
    name = "turboedit",
    version,
    about = "LLM-optimized file editing — MCP server and direct CLI",
    long_about = "Run TurboEdit as an MCP server with `turboedit serve` (the default), or call a tool directly with `turboedit <tool> [args]`.\n\n\
        Save the current directory with `turboedit profile create docs` (read-only by default). \
        Print its MCP entry with `turboedit mcp config docs`, or use `turboedit --profile docs read README.md`."
)]
pub struct Cli {
    /// Use the saved directory and access mode for a project.
    #[arg(long, global = true)]
    pub profile: Option<String>,

    /// Set file access. Only allow-all permits processes and Git, without prompts.
    #[arg(long, global = true, value_parser = profiles::parse_access, value_name = "read-only|read-write|allow-all")]
    pub access: Option<AccessMode>,

    /// Default working directory. With `--root`, this is exposed as the
    /// `workspace` root.
    #[arg(short, long, global = true, env = "TURBOEDIT_WORKING_DIR")]
    pub working_dir: Option<PathBuf>,

    /// Additional named filesystem root (`NAME=PATH`). Repeat for multiple
    /// folders. Paths can be addressed as `@NAME/relative/path`.
    #[arg(long = "root", value_name = "NAME=PATH", global = true, action = clap::ArgAction::Append)]
    pub roots: Vec<String>,

    /// Root used for paths without an explicit `@NAME` prefix.
    #[arg(long, global = true, env = "TURBOEDIT_DEFAULT_ROOT")]
    pub default_root: Option<String>,

    /// Allow the MCP `turboedit__add_root` tool to add folders at runtime.
    /// Additions still require interactive user approval.
    #[arg(long, global = true, env = "TURBOEDIT_ALLOW_RUNTIME_ROOTS")]
    pub allow_runtime_roots: bool,

    /// Expose separate MCP tools for each operation in serve and list-tools.
    #[arg(long, global = true)]
    pub legacy_tools: bool,

    /// Output format for direct tool invocations.
    #[arg(long, global = true, value_enum, default_value_t = OutputFormat::Json)]
    pub format: OutputFormat,

    /// Bypass the permission policy entirely. Use only in trusted automation
    /// (CI, scripts you wrote yourself).
    #[arg(long, global = true, env = "TURBOEDIT_AUTO_APPROVE")]
    pub auto_approve: bool,

    /// Deny exec, Git writes and real bulk moves/deletes. File editing remains enabled.
    #[arg(long, global = true, conflicts_with = "auto_approve")]
    pub strict_policy: bool,

    /// Log level (trace, debug, info, warn, error). Logs go to stderr.
    #[arg(long, global = true, default_value = "warn")]
    pub log_level: String,

    /// Log format (text or json). Logs go to stderr.
    #[arg(long, global = true, value_enum, default_value_t = LogFormat::Text, env = "TURBOEDIT_LOG_FORMAT")]
    pub log_format: LogFormat,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogFormat {
    #[default]
    Text,
    Json,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum OutputFormat {
    /// Compact JSON, one line. Default — easiest to pipe into jq.
    Json,
    /// Pretty-printed JSON.
    Pretty,
    /// Just the top-level result data, pretty-printed (no envelope).
    Plain,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run as an MCP server (default).
    Serve(ServeArgs),

    /// Create and manage named project profiles.
    #[command(subcommand)]
    Profile(ProfileCommand),
    /// Generate MCP client configuration for saved projects.
    #[command(subcommand)]
    Mcp(McpCommand),
    /// Preview stale snapshot databases for missing projects.
    Cleanup {
        /// Minimum number of inactive days.
        #[arg(long, default_value_t = 30)]
        older_than_days: u32,
        /// Permanently delete the listed databases and their SQLite sidecars.
        #[arg(long)]
        apply: bool,
    },

    // --- file ops ---
    /// Read a file and print its contents.
    Read { path: String },
    /// Read line range [start, end] (1-indexed, inclusive).
    ReadLines {
        path: String,
        #[arg(long)]
        start: usize,
        #[arg(long)]
        end: Option<usize>,
    },
    /// Read byte range [start, end) from a file.
    ReadRange {
        path: String,
        #[arg(long)]
        start: u64,
        #[arg(long)]
        end: Option<u64>,
    },
    /// First N lines of a file.
    Head {
        path: String,
        #[arg(long, default_value_t = 50)]
        lines: usize,
    },
    /// Last N lines of a file.
    Tail {
        path: String,
        #[arg(long, default_value_t = 50)]
        lines: usize,
    },
    /// Write or overwrite a file.
    Write {
        path: String,
        /// Content to write. Use `--from-file PATH` to read from disk, or `-`
        /// to read from stdin.
        #[arg(long)]
        from_file: Option<String>,
        /// Inline content (overridden by --from-file).
        #[arg(long)]
        content: Option<String>,
        /// Preview the unified diff without writing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Apply SEARCH/REPLACE blocks to a file.
    Edit {
        path: String,
        /// SEARCH/REPLACE block source. Use `--edits-file PATH` or `-` for stdin.
        #[arg(long)]
        edits_file: Option<String>,
        #[arg(long)]
        edits: Option<String>,
        #[arg(long)]
        expected_hash: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Insert text before a 1-indexed line.
    InsertLines {
        path: String,
        /// 1-indexed line to insert before; use line_count + 1 to append.
        #[arg(long)]
        line: usize,
        /// Text to insert. Use `--from-file PATH` or `-` for stdin.
        #[arg(long)]
        from_file: Option<String>,
        #[arg(long)]
        content: Option<String>,
        #[arg(long)]
        expected_hash: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Delete a file (idempotent).
    Delete { path: String },
    /// Move/rename a file.
    Move { from: String, to: String },
    /// Copy a file.
    Copy { from: String, to: String },
    /// List a directory (non-recursive).
    Ls { path: String },
    /// Make a directory (recursive, idempotent).
    Mkdir { path: String },
    /// Tree view of a directory.
    Tree {
        path: String,
        #[arg(long, default_value_t = 3)]
        depth: usize,
    },
    /// File stats (size, mtime, etc.).
    Stat { path: String },
    /// Recursive list with optional glob.
    ListFiles {
        #[arg(long)]
        pattern: Option<String>,
        #[arg(long)]
        max_depth: Option<usize>,
        #[arg(long)]
        include_hidden: bool,
        /// Exclusion globs relative to the selected directory (repeatable).
        #[arg(long)]
        exclude: Vec<String>,
        /// File extension filters (repeatable, e.g. `--file-type rs`).
        #[arg(long)]
        file_type: Vec<String>,
        /// Inclusive lower bound on file size in bytes.
        #[arg(long)]
        min_size: Option<u64>,
        /// Inclusive upper bound on file size in bytes.
        #[arg(long)]
        max_size: Option<u64>,
        /// Skip this many matching paths in lexical order.
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Return at most this many matching paths in lexical order.
        #[arg(long)]
        limit: Option<usize>,
        /// Select a configured root name, `.`, or an absolute path inside a root
        /// (distinct from global `--root NAME=PATH`).
        #[arg(long = "in-root", value_name = "ROOT")]
        in_root: Option<String>,
    },

    // --- search ---
    /// Search a single file for a pattern.
    Find { path: String, pattern: String },
    /// Search across files.
    FindAll {
        pattern: String,
        #[arg(long, default_value = ".")]
        directory: String,
        #[arg(long)]
        glob: Option<String>,
        #[arg(long)]
        max_depth: Option<usize>,
    },
    /// Find and replace across files. Always do --dry-run first.
    Replace {
        pattern: String,
        replacement: String,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        regex: bool,
        #[arg(long)]
        case_insensitive: bool,
        #[arg(long)]
        whole_word: bool,
        /// Glob patterns restricting files to search (repeatable).
        #[arg(long)]
        path: Vec<String>,
        /// Select a configured root name, `.`, or an absolute path inside a root
        /// (distinct from global `--root NAME=PATH`).
        #[arg(long = "in-root", value_name = "ROOT")]
        in_root: Option<String>,
    },
    /// Diff two files.
    Diff { path1: String, path2: String },
    /// Diff two snapshot versions of a file.
    DiffVersions {
        path: String,
        hash1: String,
        hash2: String,
    },
    /// 3-way merge using a snapshot hash as base.
    Merge {
        path: String,
        #[arg(long)]
        base_hash: String,
        /// Read their content from a file (or `-` for stdin).
        #[arg(long)]
        from_file: Option<String>,
        /// Inline their content (overridden by --from-file).
        #[arg(long)]
        content: Option<String>,
    },
    /// Create or apply unified diff patches.
    #[command(subcommand)]
    Patch(PatchCommand),
    /// Semantic search: list functions/classes/structs in a file.
    Semantic { path: String },

    // --- snapshots ---
    /// Snapshot a file.
    Snapshot {
        path: String,
        #[arg(short, long)]
        message: Option<String>,
    },
    /// Rollback a file to a snapshot hash.
    Rollback { path: String, hash: String },
    /// List snapshots for a file.
    Snapshots { path: String },
    /// Clear snapshot history for a file.
    ClearHistory { path: String },
    /// Workspace-wide snapshot.
    WorkspaceSnapshot {
        message: String,
        #[arg(long)]
        filter: Vec<String>,
    },
    /// Restore a workspace snapshot.
    RestoreWorkspace { hash: String },
    /// List workspace snapshots.
    WorkspaceSnapshots,

    // --- commands ---
    /// Run a command (policy-gated).
    Exec(ExecArgs),
    /// Locate a binary on PATH.
    Which { command: String },
    /// Show OS / shell / PATH / toolchain versions.
    EnvInfo,

    // --- git ---
    /// Git operations.
    #[command(subcommand)]
    Git(GitCommand),

    // --- json ---
    /// JSON operations.
    #[command(subcommand)]
    Json(JsonCommand),

    // --- bulk ---
    /// Bulk move files matching a glob.
    BulkMove {
        pattern: String,
        destination: String,
        #[arg(long)]
        dry_run: bool,
    },
    /// Bulk delete files matching a glob.
    BulkDelete {
        pattern: String,
        #[arg(long)]
        dry_run: bool,
    },
    /// Find files larger than N bytes.
    LargeFiles {
        #[arg(long)]
        threshold_bytes: u64,
    },
    /// Find duplicate files (BLAKE3 content hash).
    Duplicates,

    // --- diagnostics ---
    /// Health check (config, snapshot store, capabilities, policy).
    Health,
    /// Effective permission policy.
    GetPolicy,
    /// Print working directory info.
    Cwd,
    /// List configured filesystem roots.
    Roots,
    /// Print all available tools as JSON.
    ListTools,
}

#[derive(Subcommand, Debug)]
pub enum PatchCommand {
    /// Create a unified diff patch comparing the current file with proposed content.
    Create {
        path: String,
        /// Read proposed content from a file (or `-` for stdin).
        #[arg(long)]
        from_file: Option<String>,
        /// Inline proposed content (overridden by --from-file).
        #[arg(long)]
        content: Option<String>,
    },
    /// Apply a unified diff patch to a file.
    Apply {
        path: String,
        /// Read unified diff patch from a file (or `-` for stdin).
        #[arg(long)]
        patch_file: Option<String>,
        /// Inline unified diff patch (overridden by --patch-file).
        #[arg(long)]
        patch: Option<String>,
    },
}

#[derive(Parser, Debug)]
pub struct ServeArgs {
    /// Run natively (including inside an existing VM) or in an isolated Docker checkout of HEAD.
    #[arg(
        long,
        value_enum,
        default_value = "native",
        env = "TURBOEDIT_ISOLATION"
    )]
    pub isolation: crate::isolation::Isolation,
    /// Transport mode (stdio | http | websocket).
    #[arg(short, long, default_value = "stdio")]
    pub transport: String,
    /// Port for http/websocket.
    #[arg(long, default_value_t = 3000)]
    pub port: u16,
    /// Bind address for http/websocket.
    #[arg(long, default_value = "127.0.0.1")]
    pub bind: String,
    /// Enable OpenTelemetry metrics collection.
    #[arg(long, env = "TURBOEDIT_METRICS")]
    pub enable_metrics: bool,
}

#[derive(Args, Debug)]
pub struct ExecArgs {
    /// Command to run. Use `--` to separate command args from CLI flags.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 1..)]
    pub argv: Vec<String>,
    /// Working directory for the child (default: server cwd).
    #[arg(long)]
    pub cwd: Option<String>,
    /// Per-call timeout in seconds.
    #[arg(long)]
    pub timeout: Option<u64>,
    /// Max bytes to capture from stdout/stderr.
    #[arg(long)]
    pub output_cap: Option<usize>,
    /// Pass stdin content. Use `-` to read from stdin.
    #[arg(long)]
    pub stdin: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum GitCommand {
    /// `git status`.
    Status,
    /// `git diff` (read-only).
    Diff {
        #[arg(long)]
        staged: bool,
        #[arg(long)]
        base: Option<String>,
        paths: Vec<String>,
    },
    /// `git log` (read-only).
    Log {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        path: Option<String>,
    },
    /// `git show REF` (read-only).
    Show { reference: String },
    /// List branches (read-only).
    Branches,
    /// `git blame PATH` (read-only).
    Blame {
        path: String,
        #[arg(long)]
        line: Option<u32>,
    },
    /// `git add PATHS…` (policy-gated).
    Add { paths: Vec<String> },
    /// `git commit -m MESSAGE` (policy-gated).
    Commit {
        #[arg(short, long)]
        message: String,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        amend: bool,
        #[arg(long)]
        no_verify: bool,
    },
    /// `git checkout TARGET` (policy-gated).
    Checkout {
        target: String,
        #[arg(short = 'b', long)]
        create: bool,
    },
    /// `git reset` (policy-gated).
    Reset {
        #[arg(long)]
        target: Option<String>,
        #[arg(long, value_enum, default_value_t = ResetModeArg::Mixed)]
        mode: ResetModeArg,
        paths: Vec<String>,
    },
    /// Create a branch (policy-gated).
    BranchCreate {
        name: String,
        start_point: Option<String>,
    },
    /// Delete a branch (policy-gated).
    BranchDelete {
        name: String,
        #[arg(long)]
        force: bool,
    },
    /// `git stash` (policy-gated except `list`).
    Stash {
        #[arg(value_enum)]
        action: StashActionArg,
        #[arg(short, long)]
        message: Option<String>,
        #[arg(long)]
        include_untracked: bool,
    },
}

#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum ResetModeArg {
    Soft,
    Mixed,
    Hard,
}

impl From<ResetModeArg> for GitResetMode {
    fn from(a: ResetModeArg) -> Self {
        match a {
            ResetModeArg::Soft => GitResetMode::Soft,
            ResetModeArg::Mixed => GitResetMode::Mixed,
            ResetModeArg::Hard => GitResetMode::Hard,
        }
    }
}

#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum StashActionArg {
    Push,
    Pop,
    Apply,
    Drop,
    List,
}

impl From<StashActionArg> for GitStashAction {
    fn from(a: StashActionArg) -> Self {
        match a {
            StashActionArg::Push => GitStashAction::Push,
            StashActionArg::Pop => GitStashAction::Pop,
            StashActionArg::Apply => GitStashAction::Apply,
            StashActionArg::Drop => GitStashAction::Drop,
            StashActionArg::List => GitStashAction::List,
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum JsonCommand {
    /// Get a value via JSONPath (e.g. `$.name`).
    Get { path: String, json_path: String },
    /// Set a value via a dot/bracket path. Value is parsed as JSON.
    Set {
        path: String,
        json_path: String,
        value: String,
    },
    /// Merge updates into a JSON file.
    Merge { path: String, updates: String },
}

// =====================================================================
// Run
// =====================================================================

// Check the merged global options. Clap can otherwise miss conflicts when
// the two flags are on opposite sides of a subcommand.
fn validate_options(cli: &Cli) -> Result<(), &'static str> {
    let roots = cli.working_dir.is_some() || !cli.roots.is_empty() || cli.default_root.is_some();
    let policy = cli.allow_runtime_roots || cli.auto_approve || cli.strict_policy;
    if cli.profile.is_some() && (roots || policy || cli.access.is_some()) {
        return Err(
            "--profile fixes the project and access mode. Remove conflicting root and policy settings",
        );
    }
    if cli.access.is_some() && policy {
        return Err(
            "--access conflicts with --auto-approve, --strict-policy and --allow-runtime-roots",
        );
    }
    if matches!(
        cli.command,
        Some(Command::Profile(_) | Command::Mcp(_) | Command::Cleanup { .. })
    ) && (cli.profile.is_some()
        || roots
        || policy
        || (cli.access.is_some()
            && !matches!(
                cli.command,
                Some(Command::Profile(ProfileCommand::Create { .. }))
            )))
    {
        return Err(
            "management commands do not accept workspace or policy settings. Only profile create accepts --access",
        );
    }
    Ok(())
}

pub async fn run(cli: Cli) -> ExitCode {
    if let Err(message) = validate_options(&cli) {
        eprintln!("turboedit: {message}");
        return ExitCode::from(2);
    }
    match &cli.command {
        Some(Command::Cleanup {
            older_than_days,
            apply,
        }) => {
            let result = turboedit_tools::storage::cleanup(*older_than_days, *apply)
                .map(|stores| {
                    serde_json::json!({
                        "dry_run": !apply,
                        "bytes": stores.iter().map(|store| store.bytes).sum::<u64>(),
                        "count": stores.len(),
                        "stores": stores,
                    })
                })
                .map_err(Into::into);
            return emit(result, cli.format);
        }
        Some(Command::Profile(action)) => {
            return emit(
                profiles::manage(action, cli.access).map_err(Into::into),
                cli.format,
            );
        }
        Some(Command::Mcp(action)) => {
            return match profiles::mcp(action) {
                Ok(config) => {
                    println!("{config}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("turboedit: {error:#}");
                    ExitCode::FAILURE
                }
            };
        }
        _ => {}
    }

    let roots = match root_resolver_from_cli(&cli) {
        Ok(roots) => roots,
        Err(error) => {
            eprintln!("turboedit: {error}");
            return ExitCode::from(2);
        }
    };

    let policy_cfg = if cli.strict_policy {
        PolicyConfig {
            default: turboedit_tools::DefaultPolicy::Deny,
            allowlist: Vec::new(),
            ..PolicyConfig::default()
        }
    } else {
        PolicyConfig {
            auto_approve: cli.auto_approve,
            ..PolicyConfig::default()
        }
    };

    // serve subcommand short-circuits — runs the MCP server
    if matches!(&cli.command, None | Some(Command::Serve(_))) {
        let serve_args = match cli.command {
            Some(Command::Serve(a)) => a,
            _ => match ServeArgs::try_parse_from(["serve"]) {
                Ok(args) => args,
                Err(error) => {
                    eprintln!("{error}");
                    return ExitCode::from(2);
                }
            },
        };
        if serve_args.isolation == crate::isolation::Isolation::Docker {
            return match crate::isolation::run(
                &roots,
                &serve_args,
                cli.legacy_tools,
                cli.allow_runtime_roots,
                &policy_cfg,
                &cli.log_level,
            ) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("turboedit: {error:#}");
                    ExitCode::FAILURE
                }
            };
        }
        return match crate::server_runtime::run(
            roots,
            cli.allow_runtime_roots,
            policy_cfg,
            serve_args,
            cli.legacy_tools,
            &cli.log_level,
            cli.log_format,
        )
        .await
        {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("turboedit: {}", e);
                ExitCode::from(1)
            }
        };
    }

    // Direct tool invocation — initialise logger to stderr and dispatch.
    init_cli_logger(&cli.log_level, cli.log_format);

    let command = match cli.command {
        Some(command) => command,
        None => return ExitCode::SUCCESS,
    };
    if matches!(command, Command::ListTools) {
        let result = list_tools_json_with_roots(roots, cli.legacy_tools).await;
        return emit(result, cli.format);
    }

    let tools = build_tools_with_roots(roots, policy_cfg);
    let result = dispatch(&tools, command).await;
    emit(result, cli.format)
}

fn build_tools_with_roots(roots: RootResolver, policy: PolicyConfig) -> McpTools {
    let file_tools = FileTools::with_resolver(roots, FileToolsConfig::default());
    McpTools::with_policy(file_tools, policy)
}

fn root_resolver_from_cli(cli: &Cli) -> std::result::Result<RootResolver, String> {
    if let Some(name) = &cli.profile {
        return profiles::resolve(name).map_err(|e| format!("{e:#}"));
    }
    let mut roots = cli
        .roots
        .iter()
        .map(|spec| NamedRoot::parse_spec(spec))
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let has_explicit_working_dir = cli.working_dir.is_some();
    if let Some(working_dir) = &cli.working_dir {
        if roots.iter().any(|root| root.name == "workspace") {
            return Err(
                "`workspace` is reserved when --working-dir is also supplied; choose another --root name"
                    .to_string(),
            );
        }
        roots.push(NamedRoot::new("workspace", working_dir));
    }

    if roots.is_empty() {
        let cwd = std::env::current_dir()
            .map_err(|error| format!("failed to determine current directory: {error}"))?;
        roots.push(NamedRoot::new("workspace", cwd));
    }

    let default_root = cli.default_root.clone().or_else(|| {
        if has_explicit_working_dir {
            Some("workspace".to_string())
        } else {
            None
        }
    });

    let roots = RootResolver::new(roots, default_root).map_err(|error| error.to_string())?;
    Ok(match cli.access {
        Some(mode) => roots.with_access(mode),
        None => roots,
    })
}

fn init_cli_logger(level: &str, log_format: LogFormat) {
    use tracing_subscriber::{EnvFilter, fmt};

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::try_new(level).unwrap_or_else(|_| EnvFilter::new("warn")));
    match log_format {
        LogFormat::Text => {
            let _ = fmt()
                .with_env_filter(filter)
                .with_writer(std::io::stderr)
                .try_init();
        }
        LogFormat::Json => {
            let _ = fmt()
                .json()
                .with_env_filter(filter)
                .with_writer(std::io::stderr)
                .try_init();
        }
    }
}

async fn dispatch(tools: &McpTools, cmd: Command) -> ProtocolResult<serde_json::Value> {
    use Command as C;
    match cmd {
        C::Serve(_) | C::Profile(_) | C::Mcp(_) | C::Cleanup { .. } => {
            unreachable!("handled before dispatch")
        }

        // file ops
        C::Read { path } => tools.read_file(path).await,
        C::ReadLines { path, start, end } => tools.read_lines(path, start, end).await,
        C::ReadRange { path, start, end } => tools.read_range(path, start, end).await,
        C::Head { path, lines } => tools.head(path, lines).await,
        C::Tail { path, lines } => tools.tail(path, lines).await,
        C::Write {
            path,
            from_file,
            content,
            dry_run,
        } => {
            let body = read_text_input(from_file, content, "content")?;
            tools.write_file(path, body, dry_run).await
        }
        C::Edit {
            path,
            edits_file,
            edits,
            expected_hash,
            dry_run,
        } => {
            let body = read_text_input(edits_file, edits, "edits")?;
            tools.edit_file(path, body, expected_hash, dry_run).await
        }
        C::InsertLines {
            path,
            line,
            from_file,
            content,
            expected_hash,
            dry_run,
        } => {
            let body = read_text_input(from_file, content, "content")?;
            tools
                .insert_lines(path, line, body, expected_hash, dry_run)
                .await
        }
        C::Delete { path } => tools.delete_file(path).await,
        C::Move { from, to } => tools.move_file(from, to).await,
        C::Copy { from, to } => tools.copy_file(from, to).await,
        C::Ls { path } => tools.list_directory(path).await,
        C::Mkdir { path } => tools.create_directory(path).await,
        C::Tree { path, depth } => tools.tree(path, Some(depth)).await,
        C::Stat { path } => tools.file_stats(path).await,
        C::ListFiles {
            pattern,
            max_depth,
            include_hidden,
            exclude,
            file_type,
            min_size,
            max_size,
            offset,
            limit,
            in_root,
        } => {
            let opts = ListFilesOptions {
                max_depth,
                include_hidden,
                file_types: if file_type.is_empty() {
                    None
                } else {
                    Some(file_type)
                },
                exclude,
                min_size_bytes: min_size,
                max_size_bytes: max_size,
                offset,
                limit,
                ..Default::default()
            };
            tools
                .list_files_for_root(in_root.as_deref(), pattern, Some(opts))
                .await
        }

        // search
        C::Find { path, pattern } => tools.find_in_file(path, pattern).await,
        C::FindAll {
            pattern,
            directory,
            glob,
            max_depth,
        } => {
            tools
                .find_in_files(pattern, Some(directory), glob, max_depth)
                .await
        }
        C::Replace {
            pattern,
            replacement,
            dry_run,
            regex,
            case_insensitive,
            whole_word,
            path,
            in_root,
        } => {
            let defaults = FindAndReplaceOptions::default();
            let opts = FindAndReplaceOptions {
                paths: if path.is_empty() {
                    defaults.paths
                } else {
                    path
                },
                regex,
                case_sensitive: !case_insensitive,
                whole_word,
                dry_run,
                ..defaults
            };
            tools
                .find_and_replace_for_root(in_root.as_deref(), pattern, replacement, Some(opts))
                .await
        }
        C::Diff { path1, path2 } => tools.diff_files(path1, path2).await,
        C::DiffVersions { path, hash1, hash2 } => tools.diff_versions(path, hash1, hash2).await,
        C::Merge {
            path,
            base_hash,
            from_file,
            content,
        } => {
            let body = read_text_input(from_file, content, "content")?;
            tools.merge_file(path, base_hash, body).await
        }
        C::Patch(p) => match p {
            PatchCommand::Create {
                path,
                from_file,
                content,
            } => {
                let body = read_text_input(from_file, content, "content")?;
                tools.create_patch(path, body).await
            }
            PatchCommand::Apply {
                path,
                patch_file,
                patch,
            } => {
                let body = read_text_input(patch_file, patch, "patch")?;
                tools.apply_patch(path, body).await
            }
        },
        C::Semantic { path } => tools.semantic_search(path).await,

        // snapshots
        C::Snapshot { path, message } => tools.snapshot(path, message).await,
        C::Rollback { path, hash } => tools.rollback(path, hash).await,
        C::Snapshots { path } => tools.list_snapshots(path).await,
        C::ClearHistory { path } => tools.clear_history(path).await,
        C::WorkspaceSnapshot { message, filter } => {
            let f = if filter.is_empty() {
                None
            } else {
                Some(filter)
            };
            tools.create_workspace_snapshot(message, f).await
        }
        C::RestoreWorkspace { hash } => tools.restore_workspace_snapshot(hash).await,
        C::WorkspaceSnapshots => tools.list_workspace_snapshots().await,

        // commands
        C::Exec(args) => {
            if args.argv.is_empty() {
                return Err(box_str("exec requires a command"));
            }
            let mut argv = args.argv;
            let command = argv.remove(0);
            let stdin = match args.stdin.as_deref() {
                Some("-") => Some(read_stdin_to_end()?),
                Some(s) => Some(s.to_string()),
                None => None,
            };
            let opts = ExecOptions {
                cwd: args.cwd,
                env: Default::default(),
                stdin,
                timeout_secs: args.timeout,
                output_cap_bytes: args.output_cap,
            };
            // ctx=None → no elicitation; relies on allow/deny lists or auto_approve
            tools.exec(None, command, argv, opts).await
        }
        C::Which { command } => tools.which(command).await,
        C::EnvInfo => tools.env_info().await,

        // git
        C::Git(g) => dispatch_git(tools, g).await,

        // json
        C::Json(j) => dispatch_json(tools, j).await,

        // bulk
        C::BulkMove {
            pattern,
            destination,
            dry_run,
        } => {
            let opts = BulkOperationOptions {
                dry_run,
                ..Default::default()
            };
            tools
                .bulk_move(None, pattern, destination, Some(opts))
                .await
        }
        C::BulkDelete { pattern, dry_run } => {
            let opts = BulkOperationOptions {
                dry_run,
                ..Default::default()
            };
            tools.bulk_delete(None, pattern, Some(opts)).await
        }
        C::LargeFiles { threshold_bytes } => tools.find_large_files(threshold_bytes).await,
        C::Duplicates => tools.find_duplicates().await,

        // diagnostics
        C::Health => tools.health_check().await,
        C::GetPolicy => tools.get_policy().await,
        C::Cwd => tools.get_working_dir().await,
        C::Roots => Ok(serde_json::json!({
            "roots": tools.list_roots(),
            "path_syntax": "@root_name/relative/path",
        })),
        C::ListTools => unreachable!("ListTools is handled before tool dispatch"),
    }
}

async fn dispatch_git(tools: &McpTools, cmd: GitCommand) -> ProtocolResult<serde_json::Value> {
    use GitCommand as G;
    match cmd {
        G::Status => tools.git_status().await,
        G::Diff {
            staged,
            base,
            paths,
        } => {
            let opts = GitDiffOptions {
                paths,
                staged,
                base,
                context: None,
            };
            tools.git_diff(opts).await
        }
        G::Log { limit, path } => tools.git_log(Some(limit), path).await,
        G::Show { reference } => tools.git_show(reference).await,
        G::Branches => tools.git_branch_list().await,
        G::Blame { path, line } => tools.git_blame(path, line).await,
        G::Add { paths } => tools.git_add(None, paths).await,
        G::Commit {
            message,
            all,
            amend,
            no_verify,
        } => {
            tools
                .git_commit(
                    None,
                    GitCommitOptions {
                        message,
                        all,
                        amend,
                        no_verify,
                    },
                )
                .await
        }
        G::Checkout { target, create } => tools.git_checkout(None, target, create).await,
        G::Reset {
            target,
            mode,
            paths,
        } => {
            tools
                .git_reset(
                    None,
                    GitResetOptions {
                        target,
                        mode: mode.into(),
                        paths,
                    },
                )
                .await
        }
        G::BranchCreate { name, start_point } => {
            tools.git_branch_create(None, name, start_point).await
        }
        G::BranchDelete { name, force } => tools.git_branch_delete(None, name, force).await,
        G::Stash {
            action,
            message,
            include_untracked,
        } => {
            tools
                .git_stash(
                    None,
                    GitStashOptions {
                        action: action.into(),
                        message,
                        include_untracked,
                    },
                )
                .await
        }
    }
}

async fn dispatch_json(tools: &McpTools, cmd: JsonCommand) -> ProtocolResult<serde_json::Value> {
    use JsonCommand as J;
    match cmd {
        J::Get { path, json_path } => tools.json_get(path, json_path).await,
        J::Set {
            path,
            json_path,
            value,
        } => {
            let parsed: serde_json::Value = serde_json::from_str(&value)
                .map_err(|e| box_str(&format!("invalid JSON value: {}", e)))?;
            tools.json_set(path, json_path, parsed).await
        }
        J::Merge { path, updates } => {
            let parsed: serde_json::Value = serde_json::from_str(&updates)
                .map_err(|e| box_str(&format!("invalid JSON: {}", e)))?;
            tools.json_merge(path, parsed).await
        }
    }
}

fn read_text_input(
    file_arg: Option<String>,
    inline: Option<String>,
    label: &str,
) -> ProtocolResult<String> {
    if let Some(f) = file_arg {
        if f == "-" {
            return read_stdin_to_end();
        }
        return std::fs::read_to_string(&f).map_err(|e| box_str(&format!("read {}: {}", f, e)));
    }
    if let Some(c) = inline {
        return Ok(c);
    }
    Err(box_str(&format!(
        "{} required: pass --content or --{}-file (or `-` for stdin)",
        label, label
    )))
}

fn read_stdin_to_end() -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    use std::io::Read;
    let mut s = String::new();
    std::io::stdin()
        .read_to_string(&mut s)
        .map_err(|e| box_str(&format!("read stdin: {}", e)))?;
    Ok(s)
}

fn box_str(msg: &str) -> Box<dyn std::error::Error + Send + Sync> {
    Box::<dyn std::error::Error + Send + Sync>::from(msg.to_string())
}

#[cfg(test)]
async fn list_tools_json(working_dir: &std::path::Path) -> ProtocolResult<serde_json::Value> {
    list_tools_json_with_roots(RootResolver::single(working_dir), true).await
}

fn tool_annotations_json(
    annotations: Option<&turbomcp::prelude::neutral::ToolAnnotations>,
) -> serde_json::Value {
    let Some(a) = annotations else {
        return serde_json::Value::Null;
    };
    let mut map = serde_json::Map::new();
    if let Some(title) = &a.title {
        map.insert("title".into(), serde_json::Value::String(title.clone()));
    }
    if let Some(v) = a.read_only_hint {
        map.insert("readOnlyHint".into(), serde_json::Value::Bool(v));
    }
    if let Some(v) = a.destructive_hint {
        map.insert("destructiveHint".into(), serde_json::Value::Bool(v));
    }
    if let Some(v) = a.idempotent_hint {
        map.insert("idempotentHint".into(), serde_json::Value::Bool(v));
    }
    if let Some(v) = a.open_world_hint {
        map.insert("openWorldHint".into(), serde_json::Value::Bool(v));
    }
    serde_json::Value::Object(map)
}

async fn list_tools_json_with_roots(
    roots: RootResolver,
    legacy: bool,
) -> ProtocolResult<serde_json::Value> {
    use turbomcp::prelude::{ListToolsContext, RequestContext, WithTools, neutral};

    let server = crate::tools::TurboEditServer::ephemeral_with_root_resolver(roots)
        .catalog(legacy)
        .await
        .map_err(|e| box_str(&format!("catalog: {e}")))?;
    let ctx = ListToolsContext::new(RequestContext::default());
    let listed = server
        .list_tools(&ctx, neutral::ListParams::new())
        .await
        .map_err(|error| box_str(&format!("list tools: {error}")))?;
    let tools: Vec<_> = listed
        .tools
        .into_iter()
        .map(|tool| {
            serde_json::json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.input_schema,
                "output_schema": tool.output_schema,
                "annotations": tool_annotations_json(tool.annotations.as_ref()),
            })
        })
        .collect();
    let count = tools.len();
    Ok(serde_json::json!({"tools": tools, "count": count}))
}

fn emit(result: ProtocolResult<serde_json::Value>, fmt: OutputFormat) -> ExitCode {
    match result {
        Ok(v) => {
            let failed = v.get("success").is_some_and(|ok| ok == false);
            let payload = match fmt {
                OutputFormat::Json => serde_json::to_string(&v).unwrap_or_else(|_| v.to_string()),
                OutputFormat::Pretty => {
                    serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string())
                }
                OutputFormat::Plain => {
                    let inner = v.get("data").cloned().unwrap_or(v);
                    serde_json::to_string_pretty(&inner).unwrap_or_else(|_| inner.to_string())
                }
            };
            println!("{}", payload);
            if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            let body = serde_json::json!({
                "ok": false,
                "error": e.to_string()
            });
            let payload = match fmt {
                OutputFormat::Json => serde_json::to_string(&body).unwrap_or_default(),
                _ => serde_json::to_string_pretty(&body).unwrap_or_default(),
            };
            eprintln!("{}", payload);
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_named_root_is_the_default_without_working_dir() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let cli = Cli::parse_from([
            "turboedit",
            "--root",
            &format!("first={}", first.path().display()),
            "--root",
            &format!("second={}", second.path().display()),
            "read",
            "file.txt",
        ]);
        let roots = root_resolver_from_cli(&cli).unwrap();
        assert_eq!(roots.default_root_name(), "first");
        assert_eq!(roots.list()[0].name, "first");
    }

    #[test]
    fn working_dir_is_the_workspace_default_with_named_roots() {
        let workspace = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let cli = Cli::parse_from([
            "turboedit",
            "--working-dir",
            workspace.path().to_str().unwrap(),
            "--root",
            &format!("other={}", other.path().display()),
            "read",
            "file.txt",
        ]);
        let roots = root_resolver_from_cli(&cli).unwrap();
        assert_eq!(roots.default_root_name(), "workspace");
        assert_eq!(roots.list()[0].name, "workspace");
    }

    #[tokio::test]
    async fn list_tools_matches_the_mcp_server_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = list_tools_json(dir.path()).await.unwrap();
        assert!(!dir.path().join(".turboedit").exists());
        let tools = catalog["tools"].as_array().unwrap();
        let mut names: Vec<_> = tools
            .iter()
            .map(|tool| {
                assert_eq!(tool["input_schema"]["type"], "object");
                tool["name"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("turboedit__")
                    .unwrap()
                    .to_string()
            })
            .collect();
        names.sort();

        let mut expected = vec![
            "add_root",
            "apply_patch",
            "batch_edit",
            "batch_read",
            "bulk_delete",
            "bulk_move",
            "clear_history",
            "copy_file",
            "create_directory",
            "create_patch",
            "create_workspace_snapshot",
            "delete_file",
            "diff_files",
            "diff_versions",
            "edit_file",
            "env_info",
            "exec",
            "exists",
            "file_stats",
            "find_and_replace",
            "find_duplicates",
            "find_in_file",
            "find_in_files",
            "find_large_files",
            "get_working_directory",
            "get_policy",
            "git_add",
            "git_blame",
            "git_branch_create",
            "git_branch_delete",
            "git_branch_list",
            "git_checkout",
            "git_commit",
            "git_diff",
            "git_log",
            "git_reset",
            "git_show",
            "git_stash",
            "git_status",
            "head",
            "health_check",
            "insert_lines",
            "is_directory",
            "is_file",
            "json_get",
            "json_merge",
            "json_set",
            "list_directory",
            "list_files_recursive",
            "list_roots",
            "list_snapshots",
            "list_workspace_snapshots",
            "merge_file",
            "move_file",
            "read_file",
            "read_lines",
            "read_range",
            "restore_workspace_snapshot",
            "rollback",
            "semantic_search",
            "snapshot",
            "tail",
            "tree",
            "which",
            "write_file",
        ];
        expected.sort_unstable();

        assert_eq!(catalog["count"], expected.len());
        assert_eq!(names, expected);
    }

    #[tokio::test]
    async fn bulk_tools_expose_top_level_dry_run() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = list_tools_json(dir.path()).await.unwrap();
        let tools = catalog["tools"].as_array().unwrap();

        for name in ["turboedit__bulk_delete", "turboedit__bulk_move"] {
            let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
            assert_eq!(
                tool["input_schema"]["properties"]["dry_run"]["type"],
                serde_json::json!(["boolean", "null"])
            );
        }
    }

    #[test]
    fn cli_definition_passes_clap_debug_assert() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
