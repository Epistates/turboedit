# Changelog

All notable changes to TurboEdit are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

- Dual-licensed first-party code under MIT OR Apache-2.0 (Epistates, Inc.).
- Retry transient writer lock contention for up to two seconds in both
  workspace transactions and generation stores. Reader leases remain nonblocking.
- Updated TurboMCP to 4.0.0-rc.2, Tokio to
  1.55, json-patch to 6 and tree-sitter-c-sharp to 0.25.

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
