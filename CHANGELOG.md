# Changelog

All notable changes to TurboEdit are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Explicit MCP `ToolAnnotations` (`readOnlyHint`, `destructiveHint`,
  `idempotentHint`, `openWorldHint`) on all 65 operations, conservatively
  aggregated across the 19 grouped tool families and included as
  `"annotations"` in `list-tools`.
- Typed `JsonSchema` wiring for `git_diff`, `git_commit`, `git_reset`,
  `git_stash` (via `ToolOptions<...>`) and `batch_edit` (directly accepting
  `Vec<BatchEditOp>`).
- `BatchEditOp::InsertLines` (`type: "insert_lines"`) with read-only
  `dry_run` support and JSON schema exposure.
- Global `--log-format text|json` (`TURBOEDIT_LOG_FORMAT`) for structured
  stderr logs in both `serve` and direct CLI commands.
- `mcp config --client vscode` and `--client claude-code` output formats
  (alongside `json` and `codex`).
- Direct CLI parity: `read-range`, `diff-versions`, `clear-history`, `roots`,
  `merge`, `patch create`/`apply`, `list-files` filters
  (`--exclude`, `--file-type`, `--min-size`, `--max-size`, `--offset`,
  `--limit`, `--in-root`), and `replace` flags
  (`--whole-word`, `--path`, `--in-root`).
- Expanded tree-sitter symbol extraction across `.tsx`, `.jsx`, `.c`, `.hh`,
  and `.hxx`, covering Rust structs/enums/traits/impls/mods/type
  aliases/consts/statics/macros, TypeScript
  interfaces/types/enums/abstract classes, C# enums/namespaces, C/C++ enums,
  and Java annotations, plus trimmed `SemanticItem::signature` and cached
  `OnceLock<Query>` compilation.
- `turboedit-core` ergonomics: `Error::code`, `Error::is_client_error`,
  `EditConfig::exact_only`, `MatchStrategy::is_exact`, `DiffStats`,
  `diff_stats`, and runnable crate doctests (`DiffStats`/`diff_stats` also
  re-exported from `turboedit-tools`).
- `turboedit-workspace` APIs: `Workspace::abandon`, `GenerationInfo`,
  `GenerationStore::current_generation`, and `Debug` implementations for
  `Workspace`, `GenerationStore`, and `ReadView`.
- `StandardResponse::with_error_code` (`error_code` omitted when `None`).
- `PolicyConfig::with_extra_allow` and `PolicyConfig::with_extra_deny`
  deduplicating builders.

### Changed

- Dual-licensed first-party code under `MIT OR Apache-2.0` (Epistates, Inc.),
  packaging `LICENSE-MIT` and `LICENSE-APACHE` in all four crates.
- Updated Rust MSRV and CI toolchain to `1.101`, added workspace
  `unsafe_code = "forbid"` lint, and upgraded dependencies including
  `turbomcp` and `turbomcp-telemetry` from `4.0.0-rc.2` to stable `4.0.0`,
  `tokio` to `1.55`, `json-patch` to `6`, `rustix` to `1.1.7`, `thiserror`
  to `2.0.24`, and `tree-sitter-c-sharp` to `0.25.1`.
- Retry transient writer lock contention for up to two seconds (`LOCK_WAIT`)
  in both workspace transactions and generation stores. Reader leases remain
  nonblocking.
- Flattened and deduplicated `anyOf` arrays when merging conflicting option
  schemas across grouped tool families.
- Set `#[turbomcp::server(name = "turboedit", version = env!("CARGO_PKG_VERSION"))]`.
- Accelerated `find_fuzzy_match` with an exact character-frequency
  Levenshtein lower bound, scanned `find_in_file`/`find_in_files` in linear
  time via `find_matches_in_content`, sorted `find_in_files` and
  `list_files_recursive` output, determined dominant line endings once per
  `apply_blocks` call, skipped unique file sizes with streaming BLAKE3 in
  `find_duplicates`, parallelized `env_info` toolchain probes via `JoinSet`,
  and avoided redundant pre-snapshot reads in `McpTools::write_file`.
- Eliminated double rate-limiter charges in batch, workspace snapshot,
  find-and-replace, snapshot, and rollback helpers.
- Fixed `edit_file` metrics to distinguish exact vs fallback match
  strategies, cleaned up multi-line policy denial messages, and updated
  `restore_workspace_snapshot` description to reflect best-effort rollback.

### Fixed

- Re-indent replacement lines by the matched leading-whitespace delta during
  `MatchStrategy::IndentationNormalized` edits while preserving relative
  indentation.
- Reject empty `SEARCH` blocks on non-empty files with `Error::InvalidInput`.
- Fixed `read_file_lines`/`read_file_head` `truncated` detection,
  `read_file_tail` off-by-one when lacking a trailing newline, and hidden
  directory pruning in `list_files_recursive` when `respect_gitignore` is
  disabled.
- Fixed `git_branch_list` remote detection for non-`origin` remotes,
  rejected `line == Some(0)` in `git_blame`, rejected empty/whitespace commit
  messages in `git_commit`, and rejected `timeout_secs == Some(0)` in `exec`.
- Guarded negative SQLite timestamps in `list_snapshots` and replaced
  `INSERT OR REPLACE` with `ON CONFLICT DO UPDATE` plus a single window-query
  `purge_per_file_limit` preserving workspace-referenced snapshots.
- Enforced lowercase-ASCII or digit first byte on profile names to match the
  validation error message.

### Security

- Logged a startup warning when HTTP or WebSocket binds to a non-loopback
  address.
- Enabled SQLite `PRAGMA busy_timeout = 5000` and `PRAGMA foreign_keys = ON`.
- Synced the parent directory after atomic rename on Unix in `atomic_write`,
  restricted `.lock` and `roots.json` to mode `0600` on Unix, and prevented
  `tree` from following symlinks outside confinement or into directory cycles.
- Normalized exec policy keys across path separators and case (and stripped
  Windows executable extensions on Windows).

## [0.5.0] - 2026-12-12

- Added `turboedit-workspace` for macOS and Linux. It streams bytes from a
  caller-provided CAS, checks BLAKE3 preconditions, preserves Unix permissions
  and recovers interrupted commits by operation ID without MCP or SQLite.
- Added atomic generation publication, pinned read views and cleanup that
  respects active readers. Native file cloning falls back to streaming on
  filesystems without copy-on-write support.
- Moved new snapshot databases to `~/.turboedit/profiles/db/` alongside
  `config/`. Existing project-local history stays in place. Use `turboedit
  cleanup` to preview stale databases for missing workspaces.
- Added saved project profiles, server-enforced `read-only`, `read-write`
  and `allow-all` access modes, and `mcp config` for Codex and JSON clients.
- MCP discovery now groups 65 operations into 19 tools. Use `--legacy-tools`
  with `serve` or `list-tools` for the individual tool names.
- Recursive file discovery supports exclusion globs, file size bounds and
  lexically ordered pagination.

## [0.4.0] - 2026-12-11

### Added

- Optional `--strict-policy` denies process execution through `exec`, Git writes,
  and real bulk moves and deletes.
- Snapshot storage initializes local Git ignore rules for SQLite and its
  sidecars and preserves existing custom rules.

- `insert_lines` MCP tool (and `insert-lines` CLI command) for structured
  line-oriented insertion with `dry_run` and `expected_hash` support.
- `write_file` now supports `dry_run` unified-diff previews and saves the
  previous content to the snapshot store before overwriting, returning a
  `snapshot_hash` and rollback hint.
- `exec` options now advertise a concrete JSON schema (`cwd`, `env`, `stdin`,
  `timeout_secs`, `output_cap_bytes`) instead of an unconstrained value.
- `get_policy` MCP tool and CLI command expose the effective permission
  policy without waiting for a denial.
- Repeatable `--root NAME=PATH` configuration, `--default-root`, and
  `@name/relative/path` addressing for multi-folder workspaces.
- MCP `turboedit__list_roots` and `turboedit__add_root` tools. Runtime root
  additions are disabled by default and require both
  `--allow-runtime-roots` and MCP elicitation approval.
- Root-aware git and process working-directory routing, plus regression
  coverage for root confinement, nested roots, runtime additions,
  root-qualified snapshots, and root-scoped discovery/bulk operations.
  Explicit root selectors fail closed instead of falling back to the default
  root in single-root mode.
- Malformed MCP tool option objects now return `invalid options` instead of
  being silently replaced by defaults. Unknown option fields are also
  rejected, preventing misspelled safety flags from changing execution.
- `options` arguments for list/search/bulk tools now advertise typed
  object-or-string schemas, accept JSON-encoded object strings for clients
  that stringify nested arguments, and teach accepted keys on failure.
- `bulk_delete` and `bulk_move` expose a top-level `dry_run` argument in
  addition to `options.dry_run`.
- MCP client setup documentation for Claude Code, Claude Desktop, Codex,
  Cursor, Windsurf, Gemini CLI, and generic `.mcp.json` files.
- `SECURITY.md` with the threat model, reporting channel, and deployment
  guidance.
- Cross-platform CI for formatting, Clippy, tests, and doc tests.
- CI dependency auditing and weekly Dependabot updates for Cargo and GitHub
  Actions.
- Atomic file persistence for write, edit, patch, merge, JSON, streaming,
  and rollback paths. Existing file permissions are preserved.
- Regression coverage for atomic writes, concurrent stdin/stdout process
  execution, snapshot permissions, and snapshot-directory symlinks.

### Changed

- `edit_file` accepts JSON-wrapped payloads, literal `\n` escapes, and
  flexible SEARCH/REPLACE marker widths; parse errors now include the
  expected format and an input preview so callers can self-correct.
- Permission denials now name the command, the missing elicitation
  capability, and the available configuration knobs, and point to
  `health_check` for the effective policy.
- TurboMCP is consumed from crates.io as `4.0.0-beta.4`; a sibling checkout
  is no longer needed.
- File, git, process, and workspace-snapshot operations now share a
  thread-safe multi-root resolver. Snapshot keys are root-qualified wherever
  needed to prevent cross-root collisions and `@alias` ambiguity.
- Runtime root approval is bound to the canonical directory shown to the
  user; user-entered paths receive a second canonical confirmation.
- OTLP support uses the published `turbomcp-telemetry/otlp` feature.
- Snapshot lookups now preserve database failures instead of silently
  treating them as missing in-memory snapshots.
- Mutation-returned hashes now resolve consistently in `rollback`,
  `diff_versions`, and `merge_file` through a dedicated content-version
  index that does not pollute explicit snapshot listings.
- Bulk operations sort and cap their file list before approval, preserve files
  when requested snapshots fail, and reject move collisions during planning.
- Git status includes staged changes and tracks files such as `.gitignore`.
- Process deadlines include pipe I/O. Git output is bounded per stream.
- The CLI returns a failing exit code for structured operation failures.
- SQLite expiration also covers mutation versions. Clearing history retains
  file snapshots used by workspace manifests.
- Discovery, Git, and bulk root selectors accept `.` and absolute paths inside
  configured roots, including subdirectories.
- Missing workspace snapshots return `SnapshotNotFound` instead of a
  successful empty restore.
- Process stdin is written concurrently with stdout/stderr draining, avoiding
  pipe deadlocks for large bidirectional payloads.
- Direct CLI logging uses `tracing` and honors `--log-level` and `RUST_LOG`;
  unused `log` and `simple_logger` dependencies were removed.
- Snapshot directories and databases are restricted to owner-only Unix
  permissions (`0700` and `0600`).
- Workspace restore is documented as per-file best effort rather than an
  atomic whole-workspace operation.
- `json_merge` decodes stringified object/array updates and rejects scalar
  updates instead of writing a quoted JSON string as the file's root value.

### Removed

- Unused `gix_test.rs` source file.

[0.5.0]: https://github.com/epistates/turboedit/releases/tag/v0.5.0
[0.4.0]: https://github.com/epistates/turboedit/releases/tag/v0.4.0
