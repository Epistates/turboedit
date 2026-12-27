# TurboEdit

**Auditable, root-confined file editing and developer tools over MCP.**

TurboEdit is a Rust [Model Context Protocol](https://modelcontextprotocol.io)
server and direct CLI for precise filesystem operations. Its primary edit
interface is SEARCH/REPLACE blocks rather than whole-file rewrites: matching
is byte-accurate, ambiguity is an error, dry runs produce a unified diff, and
successful edits can be checked against a content hash before anything is
written.

## Highlights

- **Targeted edits** — exact, indentation-normalized, whitespace-normalized,
  and fuzzy matching with typed ambiguity errors. Non-dry-run edits write the
  exact validated result, atomically.
- **Multiple filesystem roots** — expose one or more folders with stable
  aliases and address them as `@name/path`. Each root has an independent
  canonicalization and symlink-confinement boundary.
- **Root confinement** — lexical normalization plus canonicalization of
  existing paths and nearest ancestors. Symlink chains and broken-symlink
  writes cannot escape the selected root. Delete and rename operate on the
  directory entry, so removing a link never removes its target.
- **Optimistic concurrency** — SHA-256 hashes over Unicode NFC-normalized
  content detect stale reads through `expected_hash`.
- **Snapshots** — content-addressed file snapshots and transactional
  workspace snapshots in SQLite with WAL mode. A degraded in-memory fallback
  is explicitly reported by `health_check`.
- **Semantic navigation** — tree-sitter symbol extraction across Rust,
  Python, JavaScript (`.js`/`.jsx`), TypeScript (`.ts`/`.tsx`), Go, C#,
  C/C++ (`.c`/`.cc`/`.cpp`/`.cxx`/`.h`/`.hh`/`.hxx`/`.hpp`), and Java,
  including item signatures and expanded structural definitions (Rust
  structs/enums/traits/impls/mods/type aliases/consts/statics/macros,
  TypeScript interfaces/types/enums/abstract classes, C# enums/namespaces,
  C/C++ enums, and Java annotations).
- **Workspace tooling** — SIMD search, `.gitignore`-aware traversal, JSON
  operations, typed git tools, policy-gated process execution, and MCP
  elicitation for approval.
- **Runtime root requests** — an MCP client can request another folder, but
  only when the operator enables runtime roots and the user approves the
  elicitation prompt.
- **Three transports** — stdio, HTTP, and HTTP with a WebSocket endpoint.

## Workspace crates

| Crate | Use it to |
| --- | --- |
| [turboedit-core](crates/turboedit-core/README.md) | Parse edits, preview diffs and reconcile text in memory. |
| [turboedit-workspace](crates/turboedit-workspace/README.md) | Restore bytes in place or publish atomic workspace generations with pinned readers on macOS and Linux. |
| [turboedit-tools](crates/turboedit-tools/README.md) | Embed filesystem operations, access controls and snapshot storage in Rust. |
| [turboedit-server](crates/turboedit-server/README.md) | Install the CLI and connect an MCP client. |

## Installation

### Requirements

- Rust 1.101 or newer (edition 2024).
- Git on `PATH` for the `git_*` tools.
- A C compiler for the bundled SQLite build.

TurboEdit uses the published `turbomcp` 4.0.0 crates from crates.io.
A sibling TurboMCP checkout is not required.

### Build and install from source

```bash
git clone https://github.com/epistates/turboedit.git
cd turboedit
cargo build --release --locked
cargo install --path crates/turboedit-server --locked
```

The server binary is `turboedit`. Confirm the installation and inspect the
tool catalog:

```bash
turboedit --version
turboedit --working-dir /path/to/project list-tools --format pretty
```

`list-tools` is generated from the registered MCP server catalog and includes
19 tools covering 65 operations with their input/output schemas and MCP
`ToolAnnotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`,
`openWorldHint`). It is side-effect-free: it does not create a `.turboedit`
directory.

## Project profiles

Save a directory and its access mode once, then launch it from any directory.
Each profile gets its own MCP entry, so the same client can use different
permissions for different projects.

```bash
turboedit profile create docs /path/to/docs
turboedit profile create app /path/to/app --access read-write

# Print entries for ~/.codex/config.toml
turboedit mcp config docs app --client codex

# Print VS Code mcp.json ("servers") entries
turboedit mcp config docs app --client vscode

# Print Claude Code registration commands
turboedit mcp config docs app --client claude-code

# Or print an mcpServers object for JSON clients (default)
turboedit mcp config docs app --client json
```

Merge the output into your client configuration and restart the client.
The command uses the absolute path of the running binary and prints
`turboedit-docs` and `turboedit-app` entries. It leaves client files untouched.
Each server starts with `turboedit serve --transport stdio --profile NAME`.

| Access mode | What TurboEdit permits |
| --- | --- |
| `read-only` (profile default) | Read, search, diff, inspect metadata and preview changes. No writes, snapshots, Git or command execution. |
| `read-write` | Also edit, create, move, copy and delete files, including batch and bulk changes, and use snapshots. No Git or command execution. |
| `allow-all` | Also run commands and Git without prompting, including actions normally denied. Use only with trusted clients and projects. |

TurboEdit enforces access in both the CLI and MCP tools. A client approval
cannot override a denial. Read-only sessions skip the snapshot database and
write probe. Both restricted modes skip toolchain version probes. Inspect
the effective mode with `get-policy` or the MCP `system` tool's `policy` command.

```bash
turboedit profile list --format pretty
turboedit profile show docs
turboedit --profile docs read README.md
turboedit --profile app get-policy
turboedit profile set-access app read-only
turboedit profile remove docs
```

Omitting the path on creation uses the current directory. TurboEdit keeps
configuration and snapshot history together under your home directory.

```text
~/.turboedit/profiles/
  config/<name>.json
  db/<workspace-id>/roots.json
  db/<workspace-id>/snapshots.db
```

Set `TURBOEDIT_CONFIG_DIR` to an absolute path to replace `~/.turboedit`.
Keep the profiles directory outside the projects you expose. Restart
running servers after changes. Removing a profile leaves the project,
snapshot history and client entry intact. Remove the corresponding entry
from the client as well.

For a one-off session, use `turboedit serve --working-dir . --access read-only`.
With multiple `--root` flags, one access mode applies to all roots. Profiles
fix the root and access mode. Neither profiles nor explicit modes accept
runtime root expansion, Docker isolation, `--auto-approve` or `--strict-policy`.
Without a profile or explicit access mode, the existing defaults below apply.

**Scope matters.** A profile controls calls to that server. Another server,
a shell, or a client's own tools can have separate access to the same files.
File tools remain confined to their roots in every mode. Commands launched
by `allow-all` can access anything available to the server's OS account.

## Add TurboEdit to an MCP client

<details>
<summary><strong>Claude Code, Claude Desktop, Codex, Cursor, Windsurf, Gemini CLI, and generic <code>mcp.json</code></strong></summary>

Use an absolute path to the `turboedit` binary or install it to your path (ex: ~/.local/bin) and use absolute paths to the
folders you want the client to edit. `--working-dir` exposes one folder as the
`workspace` root. Use repeatable `--root NAME=PATH` options for multiple
folders. The MCP client's own working directory is not a substitute.

### Claude Code

Register a local stdio server for the current project:

```bash
claude mcp add --transport stdio turboedit -- \
  /path/to/turboedit serve \
  --transport stdio \
  --working-dir /path/to/project
```

Use `--scope project` to write a shareable project `.mcp.json`, or
`--scope user` to make it available across projects. Verify with
`claude mcp list` or the `/mcp` command inside Claude Code.

### Claude Desktop

Edit `claude_desktop_config.json` and restart Claude Desktop:

- macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`
- Windows: `%APPDATA%\Claude\claude_desktop_config.json`

```json
{
  "mcpServers": {
    "turboedit": {
      "command": "/path/to/turboedit",
      "args": [
        "serve",
        "--transport",
        "stdio",
        "--working-dir",
        "/path/to/project"
      ]
    }
  }
}
```

### Codex CLI

Add it from the shell:

```bash
codex mcp add turboedit -- \
  /path/to/turboedit serve \
  --transport stdio \
  --working-dir /path/to/project
```

Or add the equivalent entry to `~/.codex/config.toml`:

```toml
[mcp_servers.turboedit]
command = "/path/to/turboedit"
args = [
  "serve",
  "--transport",
  "stdio",
  "--working-dir",
  "/path/to/project",
]
```

### Cursor, Windsurf, and Gemini CLI

These clients use the same `mcpServers` JSON shape. Put it in the
client-specific file:

| Client | Configuration file |
| --- | --- |
| Cursor | `.cursor/mcp.json` in a project, or `~/.cursor/mcp.json` globally |
| Windsurf | `~/.codeium/windsurf/mcp_config.json` |
| Gemini CLI | `.gemini/settings.json` in a project, or `~/.gemini/settings.json` globally |

```json
{
  "mcpServers": {
    "turboedit": {
      "command": "/path/to/turboedit",
      "args": [
        "serve",
        "--transport",
        "stdio",
        "--working-dir",
        "/path/to/project"
      ]
    }
  }
}
```

### Generic `.mcp.json`

For any client that supports the common MCP JSON configuration, the same
document can be saved as `.mcp.json`. Clients that require an explicit
transport can add `"type": "stdio"` beside `command`.

```json
{
  "mcpServers": {
    "turboedit": {
      "type": "stdio",
      "command": "/path/to/turboedit",
      "args": [
        "serve",
        "--transport",
        "stdio",
        "--working-dir",
        "/path/to/project"
      ]
    }
  }
}
```

Set `TURBOEDIT_WORKING_DIR` in the server's `env` object instead of passing
`--working-dir` if that better fits your client's configuration model.

### Multiple folders in any client

The server arguments are identical across clients; only the configuration
file or registration command changes. This `.mcp.json` exposes two folders
and makes `frontend` the default root:

```json
{
  "mcpServers": {
    "turboedit": {
      "type": "stdio",
      "command": "/path/to/turboedit",
      "args": [
        "serve",
        "--transport",
        "stdio",
        "--root",
        "frontend=/path/to/frontend",
        "--root",
        "backend=/path/to/backend",
        "--default-root",
        "frontend"
      ]
    }
  }
}
```

For Claude Code or Codex CLI, append the same arguments to the corresponding
`mcp add` command:

```bash
claude mcp add --transport stdio turboedit -- \
  /path/to/turboedit serve --transport stdio \
  --root frontend=/path/to/frontend \
  --root backend=/path/to/backend \
  --default-root frontend

codex mcp add turboedit -- \
  /path/to/turboedit serve --transport stdio \
  --root frontend=/path/to/frontend \
  --root backend=/path/to/backend \
  --default-root frontend
```

Append `--allow-runtime-roots` only if clients may request additional folders
during the session. Every runtime request still requires user approval
through MCP elicitation.

</details>

## Filesystem roots

A root is an existing directory exposed under a stable name. Relative paths
without a root prefix use the default root. Use `@name/relative/path` to
select another root:

```bash
turboedit \
  --root frontend=/path/to/frontend \
  --root backend=/path/to/backend \
  --default-root frontend \
  read @backend/src/main.rs

turboedit \
  --root frontend=/path/to/frontend \
  --root backend=/path/to/backend \
  edit @frontend/src/app.tsx --edits-file change.blocks --dry-run
```

| Option | Behavior |
| --- | --- |
| `--working-dir PATH` | Adds the `workspace` root. It remains the default unless `--default-root` names another root. |
| `--root NAME=PATH` | Adds a named root. Repeat the option to expose multiple folders. |
| `--default-root NAME` | Selects the root for paths without an explicit `@NAME` prefix. |
| `--allow-runtime-roots` | Enables MCP runtime-root requests; user elicitation approval is still required. |

When only `--root` options are supplied, the first root is the default. Root
names contain 1–64 ASCII letters, digits, `.`, `_`, or `-`; `.` and `..` are
reserved. Every configured root must exist and be a directory.
`TURBOEDIT_DEFAULT_ROOT` and `TURBOEDIT_ALLOW_RUNTIME_ROOTS` are environment
equivalents for `--default-root` and `--allow-runtime-roots`.

Absolute paths are also accepted when they fall inside a configured root.
The most specific containing root wins, so nested roots route to the deepest
matching folder. Paths outside every root are rejected. In a multi-root
configuration, `@name/...` always names a root and a misspelled name fails
closed. Discovery, bulk, and Git tools accept a configured name, `.` (the
default root), an absolute directory inside a configured root, or
`@name/subdirectory` for the optional `root` selector. Unknown names fail
with a list of configured roots.
For backward compatibility, a single-root configuration still permits
filenames beginning with a valid, unknown `@name/...` prefix. In multi-root
configurations, tool results and snapshot keys qualify `@`-prefixed files
with their root name to avoid alias ambiguity.

### Runtime root requests

Runtime roots are disabled by default. Start the server with
`--allow-runtime-roots` to let a client call `turboedit__add_root`:

```bash
turboedit serve --transport stdio \
  --root app=/path/to/app \
  --allow-runtime-roots
```

The client supplies a root name and may supply an absolute path. TurboEdit
canonicalizes the destination and asks the user through MCP elicitation
before expanding access. If the path is omitted, the first form asks the user
to enter an absolute path and a second confirmation shows the canonical
directory. Approval is bound to that canonical path; a directory replaced or
redirected before insertion is rejected. Relative paths, files, inaccessible
paths, and duplicate names are rejected. Decline and cancel responses do not
change the root set. Clients without elicitation support cannot add runtime
roots.

Runtime additions are in memory only: they disappear when the server stops
and must be requested again on the next run. Use repeatable `--root` options
for durable, operator-controlled configuration. `turboedit__workspace` with `command: "roots"`
returns the active names, canonical paths, and default-root marker.

Runtime roots are a convenience for interactive sessions, not a way for a
client to grant itself access. Keep the option disabled for unattended or
untrusted deployments.

## Running the server

```bash
# stdio (recommended for IDE and desktop MCP clients)
turboedit serve --transport stdio --working-dir /path/to/project

# Streamable HTTP
turboedit serve --transport http --bind 127.0.0.1 --port 3000 \
  --working-dir /path/to/project

# HTTP plus a WebSocket endpoint at /ws
turboedit serve --transport websocket --bind 127.0.0.1 --port 3000 \
  --working-dir /path/to/project

# Multiple roots
turboedit serve --transport stdio \
  --root app=/path/to/app \
  --root shared=/path/to/shared \
  --default-root app
```

Running `turboedit` without a subcommand starts the stdio server. Logs go to
stderr so stdout remains protocol-clean. `--log-level` and `RUST_LOG` control
verbosity, and `--log-format text|json` (`TURBOEDIT_LOG_FORMAT`) selects text
or structured JSON log lines.

HTTP and WebSocket transports do not add authentication or TLS. The default
bind address is loopback; binding to a non-loopback address logs a startup
warning. Keep it on loopback, or place the server behind an authenticated TLS
reverse proxy. Do not expose an unauthenticated listener to an untrusted
network.

## Direct CLI

The CLI uses the same `McpTools` dispatch layer as the MCP server, so file
semantics, policy checks, and response data stay aligned.

```bash
turboedit --working-dir /path/to/project read src/main.rs
turboedit --working-dir /path/to/project edit src/main.rs \
  --edits-file change.blocks --dry-run
turboedit --working-dir /path/to/project list-tools --format pretty
turboedit --working-dir /path/to/project health --format pretty

# Address a non-default root
turboedit --root app=/path/to/app --root docs=/path/to/docs \
  read @docs/guide.md

# Additional CLI operations
turboedit --working-dir /path/to/project read-range src/main.rs --start 0 --end 128
turboedit --working-dir /path/to/project list-files \
  --exclude 'target/**' --file-type rs --min-size 128 --max-size 65536 \
  --offset 0 --limit 25 --in-root .
turboedit --working-dir /path/to/project replace old new \
  --whole-word --path 'src/**' --in-root . --dry-run
turboedit --working-dir /path/to/project diff-versions src/main.rs HASH1 HASH2
turboedit --working-dir /path/to/project merge src/main.rs \
  --base-hash HASH --from-file theirs.rs
turboedit --working-dir /path/to/project patch create src/main.rs \
  --from-file proposed.rs
turboedit --working-dir /path/to/project patch apply src/main.rs \
  --patch-file change.patch
turboedit --working-dir /path/to/project clear-history src/main.rs
turboedit --working-dir /path/to/project roots
```

Direct CLI output is a JSON envelope by default. `--format pretty` indents
it; `--format plain` prints the top-level `data` value. Successful commands
exit 0. A structured result with `success: false` stays on stdout and exits
1, including when a child process fails. Dispatch errors print
`{"ok":false,"error":...}` to stderr and exit 1.

## MCP tools

Use the `turboedit__` prefix and pass `command` alongside the operation's
arguments. For example, call `turboedit__json` with the following input.

```json
{"command":"get","path":"package.json","json_path":"$.version"}
```

| Tool suffix | Commands |
| --- | --- |
| `read` | file, lines, range, head, tail |
| `write` | file, insert |
| `edit` | file, replace |
| `batch` | read, edit |
| `file` | stats, exists, is_file, is_directory, move, copy, delete |
| `directory` | list, tree, create |
| `find` | files, in_file, in_files, large, duplicates, semantic |
| `diff` | files, versions |
| `patch` | create, apply, merge |
| `json` | get, set, merge |
| `bulk` | move, delete |
| `snapshot` | create, list, restore, clear, workspace_create, workspace_list, workspace_restore |
| `git_read` | status, diff, log, show, branches, blame |
| `git_write` | add, commit, checkout, reset, branch_create, branch_delete, stash |
| `workspace` | roots, cwd |
| `system` | environment, policy, health |

`exec`, `which`, and `add_root` remain standalone. For `exec` and `which`,
`command` still names the executable. Review client allowlists before switching.
A tool-level grant covers every command in that family, including writes in
`json`, `batch`, `file`, `directory`, `patch`, and `snapshot`. Server-side
permission checks still apply to each operation.

Every operation declares explicit MCP `ToolAnnotations` (`readOnlyHint`,
`destructiveHint`, `idempotentHint`, and `openWorldHint`). The 19 grouped
tools aggregate those hints conservatively across their member commands
(`readOnlyHint` and `idempotentHint` require all commands; `destructiveHint`
and `openWorldHint` trigger if any command sets them). `turboedit list-tools`
emits the same camelCase `"annotations"` object for each entry.

Use `turboedit__find` with `command: "files"` to combine a root-relative glob
with extension, exclusion, depth, hidden-file, ignore and inclusive byte-size
filters. Pagination sorts matching paths lexically before applying the
zero-based offset and limit. Each request walks the directory again.

```json
{"command":"files","pattern":"**/*.rs","options":{"exclude":["target/**"],"min_size_bytes":128,"max_size_bytes":65536,"offset":0,"limit":25}}
```

With an mcpfs mount, remount to refresh cached tool names and schemas.
Use named options for typed fields or pass a full JSON object for any command.

```bash
"$mount/tools/turboedit__json" --command get --path package.json --json_path '$.version'
"$mount/tools/turboedit__bulk" '{"command":"delete","pattern":"*.tmp","dry_run":true}'
```

### Compatibility and operation reference

Use `turboedit serve --legacy-tools` for clients configured with individual
names or clients that cannot handle `oneOf` schemas. Inspect that catalog
with `turboedit list-tools --legacy-tools`. Direct CLI commands are unchanged.
The sections below use the original operation names, which also appear in
response metadata. For example, `diff_versions` maps to `diff` with
`command: "versions"` and `list_files_recursive` maps to `find` with
`command: "files"`.

### Editing and files

`read_file`, `write_file`, `edit_file`, `insert_lines`, `delete_file`,
`move_file`, `copy_file`, `read_lines`, `read_range`, `head`, `tail`,
`list_directory`,
`create_directory`, `tree`, `file_stats`, `exists`, `is_file`, `is_directory`,
`get_working_directory`, `list_files_recursive`, `batch_read`, `batch_edit`,
`bulk_move`, `bulk_delete`, `find_large_files`, `find_duplicates`.

File-path arguments accept the root syntax described above. The MCP discovery
and bulk tools `list_files_recursive`, `find_and_replace`, `bulk_move`,
`bulk_delete`, `find_large_files`, and `find_duplicates` accept an optional
`root` name, `.`, or an absolute path inside a configured root and operate
only within that selection. For `bulk_move`, a relative destination is
relative to the selected directory. An absolute destination or explicit
`@name/...` destination can select another root.

Preview bulk operations with `dry_run: true`. Either the top-level flag or
`options.dry_run` enables preview, even if the other flag is false. Each call
sorts matching paths and selects up to `options.max_files` (default 100,
capped at the batch limit) before requesting permission. A later call
discovers files again. Moves flatten filenames into the destination and
reject duplicate or existing targets during planning. By default, a failed
snapshot skips that file and marks the result unsuccessful. Binary files
require an explicit `create_snapshots: false` because snapshots store UTF-8.

### Root management

`list_roots`, `add_root`.

`list_roots` reports configured roots and the default. `add_root` is available
for MCP elicitation-based runtime requests and remains disabled unless the
server was started with `--allow-runtime-roots`.

### Search, patches, and structured data

`find_in_file`, `find_in_files`, `find_and_replace`, `diff_files`,
`semantic_search`, `create_patch`, `apply_patch`, `merge_file`, `json_get`,
`json_set`, `json_merge`, `diff_versions`.

- `json_get` queries with JSONPath through `serde_json_path`.
- `json_set` mutates a dot/bracket path such as `$.server.port` or
  `$.items[0].name`, creates intermediate containers, and writes canonical
  pretty JSON.
- `json_merge` applies an RFC 7396 JSON Merge Patch: objects merge
  recursively, arrays are replaced, and `null` removes a key. It accepts a
  JSON object/array directly or a JSON-encoded object/array string, and
  rejects scalar updates rather than writing a quoted string.

### Snapshots

`snapshot`, `rollback`, `list_snapshots`, `clear_history`,
`create_workspace_snapshot`, `restore_workspace_snapshot`,
`list_workspace_snapshots`.

### Git

`git_status`, `git_diff`, `git_log`, `git_show`, `git_branch_list`,
`git_blame`, `git_add`, `git_commit`, `git_checkout`, `git_reset`,
`git_branch_create`, `git_branch_delete`, `git_stash`.

The `read-only` and `read-write` access modes disable all Git tools.
When enabled, Git reads run without prompting. Git writes route through the
permission policy. The optional `root` selects the Git working directory.
Git operations can affect the containing repository. To compare two branches
without checking either out, pass `{"options":{"base":"main..feature"}}` to
`git_diff`. Git subprocess output is limited to 10 MiB per stream. A timeout
or output limit error can occur after a Git write has taken effect. Check
repository status before retrying.

### Process and diagnostics

`exec`, `which`, `env_info`, `get_policy`, `health_check`.

`exec` is policy-gated and supports timeouts, output limits, working
directory, environment, and stdin. Its `cwd` accepts the same root-qualified
path syntax as file tools. `command` is the executable only; `argv` is
appended directly and must not repeat the command name. `options` is an
object with optional `cwd`, `env`, `stdin`, `timeout_secs`, and
`output_cap_bytes` keys. `env_info` exposes a curated environment subset
rather than all environment variables. `health_check` reports roots,
configuration, snapshot storage, metrics, the effective permission policy
(including allowlist and denylist), and a `healthy` or `degraded` status.
`get_policy` returns just the effective policy so callers can inspect it
before attempting a policy-gated operation.

## Editing model

An edit request contains one or more blocks:

```text
    <<<<<<< SEARCH
    old text
    =======
    new text
    >>>>>>> REPLACE
```

Send plain blocks when possible. The parser also accepts JSON-wrapped
edits and can recover escaped newlines in single-line payloads.

Matching is byte-accurate, including CRLF files and Unicode content. The
fallback order is exact, indentation-normalized, whitespace-normalized, then
fuzzy matching. Fallback use is reported in warnings and strategy metadata.
If multiple locations are equally valid, the edit fails with
`AmbiguousMatch` instead of choosing one silently. Replacements preserve the
file's dominant line-ending style.

- `dry_run` returns a unified diff without writing.
- `expected_hash` adds an optimistic concurrency check and fails with
  `HashMismatch` when the file changed since it was read.
- Non-dry-run edits are applied once, then the validated content is written
  through an atomic sibling-tempfile rename. Existing file permissions are
  preserved.
- `write_file` accepts `dry_run` to preview a unified diff before an
  overwrite. Real overwrites save the previous content to the snapshot store
  and return `snapshot_hash` plus a rollback hint; new files are reported as
  unsnapshotted because there was no previous content.
- Mutating tools return content hashes that resolve in `diff_versions`,
  `merge_file`, and `rollback` through a separate content-version index. This
  does not add entries to `list_snapshots`, which remains limited to explicit
  snapshots.
- `insert_lines` inserts text before a 1-indexed line (`line_count + 1`
  appends), preserving line endings. It supports the same `dry_run` and
  `expected_hash` safeguards as `edit_file`.
- `batch_edit` accepts typed `BatchEditOp` entries (`edit`, `insert_lines`,
  `write`, `delete`), including `{"type": "insert_lines", "path": "...",
  "line": 1, "content": "...", "expected_hash": null, "dry_run": false}`.
  Unknown fields are rejected.

`merge_file` uses `reconcile-text` line reconciliation to preserve both
sides' edits. It is conflict-free text reconciliation, not semantic conflict
detection: `conflicts` remains `0` for API compatibility, so review and tests
are still required for incompatible concurrent changes.

## Snapshots and recovery

File snapshots store content by the NFC-normalized SHA-256 hash and can be
restored with `rollback`. Workspace snapshots bundle per-file hashes and are
written in a single SQLite transaction. Restoring a workspace snapshot is
per-file best effort and reports individual failures; it is not an atomic
whole-workspace transaction.

The CLI and MCP server share a database under `~/.turboedit/profiles/db/`.
The workspace ID depends on the canonical startup directories, their aliases
and the default root. Two profiles for the same directory share history.
Moving a project or changing its root set selects a different database.
Use `turboedit --profile app health` to see the active path.

Older project-local `.turboedit/snapshots.db` files remain untouched.
TurboEdit starts fresh in central storage. Preserve the old database and
its journals if you need to recover history with the previous version.

On Unix the directory is restricted to mode `0700` and the database to
`0600`. Persistent storage is required for workspace snapshots. If the
database cannot be opened, the server falls back to in-memory file snapshots
and `health_check` reports `degraded` with the reason.

Snapshot keys from non-default roots are qualified as `@name/relative/path`
so identical paths in different roots cannot collide. Default-root keys stay
relative unless the path itself begins with `@`, in which case it is qualified
with the default root name to avoid ambiguity with root aliases. Workspace
snapshots include files from all configured roots, and their manifest records
these resolvable paths. Restoring a file from a root that is no longer
configured fails for that entry and is reported in the per-file restore result.

Snapshot expiration defaults to seven days, 100 snapshots per file, and
10,000 total snapshots. File snapshots referenced by a workspace snapshot are
retained even when they exceed those limits or `clear_history` is called.
The SQLite mutation-version index has its own budget with the same limits.
Expiration runs periodically after every 100 successful snapshot or version
saves in a running instance. These are cleanup targets, not disk quotas.
Short-lived CLI processes and the in-memory fallback need separate monitoring.

### Clean up stale databases

```bash
turboedit cleanup --format pretty
turboedit cleanup --apply
```

The first command lists eligible stores and their total size. The second
checks again and permanently removes eligible databases, including workspace
snapshots, SQLite sidecars and the matching root metadata. Review the paths
first, especially when working with removable or network drives.

A database qualifies only if **all** its original roots are missing and the
store has been inactive for at least 30 days. Use `--older-than-days 90`
on both commands to change the threshold. Even at zero days, cleanup skips
open TurboEdit databases, unrecognized files, symlinks and stores with
invalid metadata. It never searches project directories or removes profiles.

## Configuration and policy

| Setting | Default | Notes |
| --- | --- | --- |
| Default root | context-dependent | Current directory as `workspace` when no root flags are given; otherwise first `--root`, or `workspace` when `--working-dir` is present. Override with `--default-root`. |
| Named roots | none | Repeat `--root NAME=PATH`; existing directories only. |
| Runtime root requests | disabled | `--allow-runtime-roots` plus MCP user approval. |
| Maximum file size | 50 MiB | Applied to reads and edits. |
| Maximum batch size | 1,000 files | Applies to batch and workspace snapshot operations. |
| Maximum traversal depth | 20 | Caller-provided depths are capped. |
| Rate limit | 100 operations/second | Shared per server instance. |
| Edit timeout | 30,000 ms | Bounds the caller's wait for CPU-intensive matching. |
| Snapshot retention | 7 days / 100 per file / 10,000 total | Set to zero to disable the corresponding limit. |

[Project profiles](#project-profiles) persist a single directory and its access
mode. Embedders can configure `FileToolsConfig` and `RootResolver`.
Runtime-added roots are process-local and are not persisted.

For an editing session without approval prompts or model-initiated builds, run

```bash
turboedit --working-dir /path/to/disposable-checkout --strict-policy serve
```

The optional `--strict-policy` clears the command allowlist and sets the
default decision to deny. It blocks `exec`, Git writes, and real bulk moves
and deletes. It conflicts with `--auto-approve`. Ordinary file tools,
including deletes, batch edits, and search and replace, remain enabled.
Git reads and environment diagnostics remain available. Run builds in an
isolated runner if the model can edit build inputs.

Without an explicit access mode, profile or strict mode, process and Git write operations use the following policy.

1. `--auto-approve` bypasses the policy. Use it only in trusted automation.
2. A matching denylist entry wins over the allowlist.
3. Common local build and inspection tools are allowlisted by default.
4. Unknown actions use MCP elicitation when the client supports it,
   otherwise they are denied.

The policy is not a sandbox. Allowlisted interpreters and build tools can
execute code and mutate files. Git operations run in the selected root and
can affect the repository containing it. Restrict the policy for untrusted
clients.

## Security and reliability

- All file tools are confined to the selected configured root. Existing paths
  and nearest existing ancestors are canonicalized to reject symlink escapes
  and unsafe broken-symlink writes.
- Whole-file text reads, writes, and edits enforce the configured maximum file size. Edits run
  CPU-intensive matching in a blocking task with a caller-side timeout.
- Writes use a temporary sibling, `flush`/`sync_all`, and rename so readers
  do not observe partial content.
- Destructive process and git operations use the permission policy. Risky
  operations can request approval through MCP elicitation.
- Runtime root additions require both operator opt-in and interactive user
  approval. Runtime paths must be absolute and canonicalized; the approval
  prompt identifies the actual directory being exposed, and insertion is
  rejected if that canonical destination changes before it is added.
- Invalid tool option objects are rejected instead of being replaced with
  defaults, and unknown option fields are rejected so a misspelled `dry_run`
  cannot silently turn a preview into a real mutation.
- The direct CLI and MCP server share the same `turboedit-tools` dispatch
  layer, which prevents behavioral drift.

Report security issues privately to the maintainers rather than opening a
public issue. See [SECURITY.md](SECURITY.md) for the threat model and
reporting guidance.

## Architecture

See [ARCHITECTURE.md](ARCHITECTURE.md) for the component, dispatch, edit
pipeline, storage, and transport design.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-targets --all-features
```

The suite covers parsing, exact and fallback matching, ambiguity rejection,
Unicode boundaries, CRLF offsets, dry-run diffs, snapshots, symlink
confinement, policy enforcement, and CLI/MCP catalog consistency.

## License

Copyright (c) 2026 Epistates, Inc. Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
