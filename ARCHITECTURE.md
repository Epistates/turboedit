# TurboEdit Architecture

## Overview

TurboEdit is a three-crate Rust workspace. The MCP transport and tool
registration layer is intentionally thin; editing, storage, policy, and
platform integrations live below it and are shared by the direct CLI.

```text
┌──────────────────────────────────────────────────────────────┐
│ turboedit-server                                             │
│ CLI · TurboMCP 4 registration · stdio / HTTP / WebSocket     │
└──────────────────────────────┬───────────────────────────────┘
                               │
┌──────────────────────────────▼───────────────────────────────┐
│ turboedit-tools                                              │
│ McpTools · PolicyEngine · FileTools · GitTools · CommandTools│
│ SnapshotStore · SemanticEngine · metrics · StandardResponse  │
└──────────────────────────────┬───────────────────────────────┘
                               │
┌──────────────────────────────▼───────────────────────────────┐
│ turboedit-core                                               │
│ EditEngine · matching · unified diffs · reconciliation       │
│ content hashes · snapshots/history · typed errors            │
└──────────────────────────────────────────────────────────────┘
```

## Dependency Responsibilities

| Component | Library | Responsibility |
|---|---|---|
| Text buffer | `ropey` | Character-safe mutation after byte spans are validated |
| Exact search | `stringzilla` | SIMD-accelerated substring search |
| Fuzzy comparison | `strsim` | Levenshtein distance and similarity |
| Diff and patch | `diffy` | Unified diff creation and patch application |
| Reconciliation | `reconcile-text` | Line-tokenized three-way text reconciliation |
| Semantic analysis | `tree-sitter` | Symbol extraction for eight language families |
| Snapshot storage | `rusqlite` | Transactional SQLite storage with WAL mode |
| Git integration | `gix` | Native status and repository inspection |
| Duplicate detection | `blake3` | Fast content hashing |
| Edit hashes | `sha2` + `unicode-normalization` | SHA-256 over NFC-normalized UTF-8 |
| Timestamps | `jiff` | RFC 3339 timestamps for workspace snapshots |
| MCP | `turbomcp` 4 | Tool schemas, dispatch, elicitation, and transports |

There is no `similar`, `dissimilar`, or `gix-object` dependency. The core
content hash is SHA-256, not BLAKE3; BLAKE3 is used where its speed is useful
for duplicate detection.

## Request And Dispatch Flow

1. `turboedit-server` exposes 61 `turboedit__*` tools. TurboMCP generates the
   advertised input schemas from the handler signatures.
2. Handlers convert the protocol result into `Json<serde_json::Value>` so MCP
   responses carry `structuredContent` plus a text mirror.
3. `McpTools` applies the common `StandardResponse` envelope and delegates to
   `FileTools`, `GitTools`, or `CommandTools`.
4. Policy errors that represent MCP control flow, such as elicitation, are
   preserved through `McpProtocolError` instead of being flattened into an
   internal error.
5. The direct CLI invokes the same `McpTools` layer. `list-tools` reads the
   generated server catalog through a side-effect-free in-memory server,
   preventing the CLI and MCP catalog from drifting.

## Edit Pipeline

`FileTools::edit_file` performs the following steps:

1. Resolve and authorize the workspace path.
2. Enforce the configured file-size limit and read UTF-8 content.
3. Verify `expected_hash` when supplied.
4. Parse SEARCH/REPLACE blocks.
5. Run matching and application once inside `spawn_blocking`; the configured
   edit timeout bounds the caller's wait.
6. Return a diff preview for `dry_run`, or write the exact validated content
   for a real edit.

The core matching cascade is:

1. Exact byte match.
2. Indentation-normalized match.
3. Whitespace-normalized match.
4. Similarity-based fuzzy match.

Every fallback reports its strategy and warnings. Multiple equally good
fallback matches produce `AmbiguousMatch`; the engine does not silently pick
the first. Match positions remain byte-accurate across CRLF and Unicode
boundaries, and replacement line endings follow the file's dominant style.

## Snapshots And Concurrency

- File snapshots are content-addressed by the core NFC-normalized SHA-256
  hash.
- Persistent snapshots use SQLite. Workspace snapshot creation writes all
  entries in one transaction and repeated identical snapshots update their
  label atomically. Expiration never deletes file snapshots referenced by a
  workspace snapshot.
- Snapshot lookup distinguishes a missing row (`SnapshotNotFound`) from a
  database failure.
- Persistent-store initialization can fall back to memory, but that state is
  exposed in `health_check` as `degraded` rather than hidden. Workspace
  snapshot operations require the persistent store.
- `expected_hash` gives edit callers optimistic concurrency control.

## Merge And JSON Semantics

`merge_file` calls `reconcile-text` with line tokenization. Both sides' edits
are reconciled without conflict markers. `MergeResult::conflicts` and
`conflict_regions` remain in the API for compatibility and are zero/empty
after successful reconciliation. This is not a semantic merge: callers must
review the result and run tests.

JSON operations have deliberately distinct contracts:

- `json_get` uses `serde_json_path` JSONPath queries.
- `json_set` accepts a dot/bracket mutation path, creates intermediate
  containers, and writes canonical pretty JSON.
- `json_merge` uses `json_patch::merge`, implementing RFC 7396.

## Security Boundaries

- Paths are normalized and canonicalized before access. Existing ancestors
  are checked so symlinks cannot redirect writes outside the workspace.
- Broken symlink targets are rejected for writes rather than followed.
  Delete and rename operate on the link entry itself, never its target.
- File size and traversal depth limits bound resource use.
- Process execution uses an allow/deny policy and can elicit approval through
  the MCP client. It does not invoke a shell unless the caller explicitly
  asks for one as the command. This is policy enforcement, not a sandbox:
  allowlisted interpreters and build tools can still execute arbitrary code.
- Git write operations are separately policy-gated; read-only git commands
  remain prompt-free.

## Observability And Health

Tracing writes to stderr. Optional OTLP export is available with the `otlp`
feature, while `--enable-metrics` installs a local meter provider when OTLP is
not compiled in.

`health_check` reports:

- `healthy` or `degraded` status;
- snapshot store type and any in-memory fallback reason;
- metrics availability;
- effective size/depth/rate-limit/edit-timeout configuration;
- capabilities that are actually enabled;
- a snapshot of the active permission policy.

## Transports

- stdio via `run_stdio()`;
- HTTP via TurboMCP's `Http` transport;
- HTTP plus WebSocket at `/ws` via `WebSocketConfig`.

TCP and Unix-socket transports are not exposed by this server.
