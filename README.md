# TurboEdit

**LLM-optimized file editing and workspace operations over MCP.**

TurboEdit is a Rust Model Context Protocol (MCP) server for precise,
auditable filesystem edits. Its primary editing interface uses
SEARCH/REPLACE blocks instead of whole-file rewrites, with byte-accurate
matching, ambiguity detection, dry-run previews, and persistent snapshots.

## Highlights

- **Targeted edits**: Exact, indentation-normalized, whitespace-normalized,
  and fuzzy matching with typed ambiguity errors.
- **Safe-by-default paths**: Workspace confinement with canonicalization,
  including symlink-chain and broken-symlink checks. Delete and rename operate
  on the directory entry, not the target of a symlink.
- **Optimistic concurrency**: SHA-256 content hashes (Unicode NFC normalized)
  detect stale reads before edits.
- **Snapshots**: Transactional file and workspace snapshots in SQLite with
  WAL mode. Workspace snapshots require persistent storage; the explicitly
  reported in-memory fallback makes `health_check` degraded.
- **Semantic navigation**: Tree-sitter symbol extraction for Rust, Python,
  JavaScript, TypeScript, Go, C#, C++, and Java.
- **Workspace tooling**: SIMD search, glob-aware traversal, JSON operations,
  typed git tools, policy-gated process execution, and MCP elicitation.
- **Three transports**: stdio, HTTP, and HTTP with a WebSocket endpoint.

## Installation

TurboEdit 0.4.0 uses TurboMCP 4. This workspace currently references a
sibling TurboMCP checkout at `../turbomcp`; clone both repositories side by
side before building from source.

```bash
git clone https://github.com/epistates/turboedit.git
git clone https://github.com/epistates/turbomcp.git
cd turboedit
cargo build --release
cargo install --path crates/turboedit-server
```

The server binary is named `turboedit`.

## Running The MCP Server

```bash
# stdio (recommended for IDE/desktop MCP clients)
turboedit serve --transport stdio --working-dir /path/to/project

# HTTP
turboedit serve --transport http --bind 127.0.0.1 --port 3000 \
  --working-dir /path/to/project

# HTTP with WebSocket endpoint at /ws
turboedit serve --transport websocket --bind 127.0.0.1 --port 3000 \
  --working-dir /path/to/project
```

Running `turboedit` without a subcommand starts the stdio server. Logs are
written to stderr so stdio protocol output stays clean.

### Direct CLI

The same tool layer is available for shell use. Direct CLI output is JSON by
default; use `--format pretty` or `--format plain` for interactive use.

```bash
turboedit --working-dir /path/to/project read src/main.rs
turboedit --working-dir /path/to/project edit src/main.rs \
  --edits-file change.blocks --dry-run
turboedit --working-dir /path/to/project list-tools --format pretty
```

`list-tools` is generated from the registered MCP server catalog and includes
all 61 tools and their input/output schemas. It is side-effect-free and does
not create a `.turboedit` directory.

## MCP Tools

Every MCP tool is prefixed with `turboedit__`.

### Editing And Files

`read_file`, `write_file`, `edit_file`, `delete_file`, `move_file`,
`copy_file`, `read_lines`, `head`, `tail`, `read_range`, `list_directory`,
`create_directory`, `tree`, `file_stats`, `exists`, `is_file`, `is_directory`,
`get_working_directory`, `list_files_recursive`, `find_in_file`,
`find_in_files`, `find_and_replace`, `diff_files`, `semantic_search`,
`create_patch`, `apply_patch`, `merge_file`, `batch_read`, `batch_edit`,
`bulk_move`, `bulk_delete`, `find_large_files`, `find_duplicates`.

### Snapshots

`snapshot`, `rollback`, `list_snapshots`, `clear_history`,
`create_workspace_snapshot`, `restore_workspace_snapshot`,
`list_workspace_snapshots`, `diff_versions`.

### JSON

- `json_get`: query with JSONPath.
- `json_set`: mutate a dot/bracket path such as `$.server.port` or
  `$.items[0].name`; writes canonical pretty JSON.
- `json_merge`: apply an RFC 7396 JSON Merge Patch. Objects merge
  recursively, arrays are replaced, and `null` removes a key.

### Git

`git_status`, `git_diff`, `git_log`, `git_show`, `git_branch_list`,
`git_blame`, `git_add`, `git_commit`, `git_checkout`, `git_reset`,
`git_branch_create`, `git_branch_delete`, `git_stash`.

Read-only git tools do not prompt. Git write operations route through the
permission policy.

### Process And Diagnostics

`exec`, `which`, `env_info`, `health_check`.

`exec` is policy-gated and supports timeouts, output limits, working
directory, environment, and stdin. `health_check` reports configuration,
snapshot storage, metrics, policy, and a `healthy` or `degraded` status.

## Editing Model

An edit request contains one or more blocks:

```text
    <<<<<<< SEARCH
    old text
    =======
    new text
    >>>>>>> REPLACE
```

Matching is byte-accurate, including CRLF files and Unicode content. If a
fallback strategy finds multiple equally valid locations, the edit fails
instead of choosing one silently. Replacements preserve the file's dominant
line-ending style.

`dry_run` returns a unified diff without writing. `expected_hash` adds an
optimistic concurrency check. Non-dry-run edits are applied once and the
validated result is what gets written.

`merge_file` uses `reconcile-text` line reconciliation to preserve both
sides' edits. It is conflict-free text reconciliation, not semantic conflict
detection: `conflicts` remains `0` for API compatibility, so review and tests
are still required for incompatible concurrent changes.

## Security And Reliability

- All file tools are confined to the configured working directory.
- Existing paths and nearest existing ancestors are canonicalized to reject
  symlink escapes and unsafe broken-symlink writes. Delete and rename do not
  follow a final symlink, so removing a link never removes its target.
- File reads/edits enforce the configured maximum file size; edits also have
  a timeout that bounds the caller's wait for CPU-intensive matching.
- Destructive process and git operations use the permission policy. Risky
  operations can request approval through MCP elicitation.
- The policy is not a sandbox: allowlisted interpreters and build tools can
  execute code, so restrict the allowlist for untrusted clients.
- Workspace snapshots are written in a SQLite transaction; rollback behavior
  is covered by integration tests.
- The direct CLI and MCP server share the same `turboedit-tools` dispatch
  layer.

## Architecture

See [ARCHITECTURE.md](ARCHITECTURE.md) for the component and dependency
overview.

## License

MIT
