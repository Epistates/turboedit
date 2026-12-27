# TurboEdit Architecture

## Overview

TurboEdit is a four-crate Rust workspace. The MCP transport and tool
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
│ McpTools · RootResolver · PolicyEngine · FileTools           │
│ GitTools · CommandTools                                      │
│ SnapshotStore · SemanticEngine · metrics · StandardResponse  │
└──────────────────────────────┬───────────────────────────────┘
                               │
┌──────────────────────────────▼───────────────────────────────┐
│ turboedit-core                                               │
│ EditEngine · matching · unified diffs · reconciliation       │
│ content hashes · snapshots/history · typed errors            │
└──────────────────────────────────────────────────────────────┘
```

The fourth crate, [turboedit-workspace](crates/turboedit-workspace/README.md),
is an independent library for callers with their own content store and audit
log. It uses directory handles, BLAKE3 over raw bytes and a file journal.
The diagram above shows the CLI and MCP dependency chain. Those tools
continue to use the existing text snapshot and SQLite APIs.

### Managed generations

For readers that need a consistent tree, `GenerationStore` publishes an
immutable generation by replacing the small `CURRENT` file. A reader locks
a generation lease in shared mode and rechecks the pointer before returning
a view. This closes the race with cleanup without holding the writer lock
while a reader scans. Writers hold a separate exclusive lock. A durable
`publishing` receipt prevents competing publications during crash recovery.
The store uses the in-place engine only inside a private candidate tree.
`GenerationStore::current_generation` inspects the published generation and
digest without acquiring the writer lock. `Workspace::abandon` discards an
`Unprepared` or `Prepared` in-place operation cleanly while keeping its ID
reserved and rejecting `Committing` or `Committed` operations.

The `ForkBackend` extension point copies individual files. For agent jobs
that require writable Git worktrees, the caller can provision an isolated
worktree separately, for example through Clove. A worktree provider owns
mounts, process lifetimes, Git state and cleanup. It can return proposed
changes to the caller for validation against a pinned base. TurboEdit
does not require a worktree provider or automatically switch running jobs.

## Dependency Responsibilities

| Component | Library | Responsibility |
|---|---|---|
| Text buffer | `ropey` | Character-safe mutation after byte spans are validated |
| Exact search | `stringzilla` | SIMD-accelerated substring search |
| Fuzzy comparison | `strsim` | Levenshtein distance and similarity |
| Diff and patch | `diffy` | Unified diff creation and patch application |
| Reconciliation | `reconcile-text` | Line-tokenized three-way text reconciliation |
| Semantic analysis | `tree-sitter` | Cached `OnceLock<Query>` symbol extraction with signatures across Rust, Python, JS/JSX, TS/TSX, Go, C#, C/C++, and Java |
| Snapshot storage | `rusqlite` | Transactional SQLite storage with WAL mode, `busy_timeout = 5000`, `foreign_keys = ON`, and `ON CONFLICT DO UPDATE` |
| Git integration | `gix` | Native status and repository inspection |
| Duplicate detection | `blake3` | Size pre-filtering plus streaming content hashing |
| Edit hashes | `sha2` + `unicode-normalization` | SHA-256 over NFC-normalized UTF-8 |
| Timestamps | `jiff` | RFC 3339 timestamps for workspace snapshots |
| MCP | `turbomcp` 4.0.0 (crates.io) | Tool schemas, annotations, dispatch, elicitation, and transports |

There is no `similar`, `dissimilar`, or `gix-object` dependency. The core
text hash uses SHA-256. Duplicate detection and workspace transactions use
BLAKE3.

## Request And Dispatch Flow

1. TurboMCP derives 65 operation schemas and explicit `ToolAnnotations`
   from the Rust handler signatures, including typed `ToolOptions<...>`
   wrappers for list, replace, bulk, exec, and all Git option structs as well
   as typed `BatchEditOp` entries. The binary uses `catalog.rs` for both
   discovery and serving. It projects those schemas into 16 command families
   and three standalone tools. Each family exposes top-level fields for named
   options (flattening and deduplicating `anyOf` branches across variants so
   properties never nest `anyOf`), conservatively aggregated
   `ToolAnnotations`, and a `oneOf` branch per command for exact validation.
   The dispatcher removes the selector and forwards the original call context
   to the typed handler. `--legacy-tools` selects the individual handlers.
   Rust embedders can call `server.catalog(false).await?` before building the
   grouped server.
2. Handlers convert the protocol result into `Json<serde_json::Value>` so MCP
   responses carry `structuredContent` plus a text mirror.
3. `McpTools` applies the common `StandardResponse` envelope and delegates to
   `FileTools`, `GitTools`, or `CommandTools`. Git handlers can clone the
   toolkit for a selected root; file and process paths share `RootResolver`.
   Discovery and bulk operations use root-scoped variants so their traversal
   and mutation sets cannot silently spill into another root.
4. Policy errors that represent MCP control flow, such as elicitation, are
   preserved through `McpProtocolError` instead of being flattened into an
   internal error.
5. The direct CLI invokes the same `McpTools` layer. `list-tools` reads the
   generated server catalog through a side-effect-free in-memory server,
   preventing the CLI and MCP catalog from drifting.

## Project profiles and access modes

The CLI resolves `--profile` from operator-owned JSON before constructing
the toolkits. Each profile binds one canonical directory to an access mode.
Management and MCP configuration generation are CLI-only. For a one-off
`--access` session, the same mode covers every configured root.
`RootResolver` carries that mode across clones and selected Git roots.

`FileTools` checks writes before filesystem changes, including snapshot
operations. Read-only sessions skip SQLite initialization and the write
probe. Restricted modes also block Git and process execution before
elicitation and omit toolchain probes. `McpTools` sets the action policy
for bulk operations and reports the active mode through diagnostics.
Both catalogs use the same handlers and keep previews available.

## Filesystem Roots

`RootResolver` owns a thread-safe `BTreeMap` of root aliases to canonical
directories. The default root is immutable for the lifetime of the process;
runtime additions share the same resolver through `Arc<RwLock<_>>`.

Path resolution follows these rules:

1. `@name/relative/path` selects the named root. A bare `@name` selects its
   top-level directory. The parser also accepts `@name:path` and the Windows
   separator form.
2. A path without a prefix uses the immutable default root.
3. An absolute path selects the most specific configured root containing it,
   which makes nested roots deterministic.
4. The candidate is lexically normalized, its longest existing ancestor is
   canonicalized, and the missing suffix is reattached. The final path must
   remain under the selected canonical root.
5. Delete and rename resolve the parent but not the final directory entry, so
   operating on a symlink affects the link rather than its target.

Non-default root paths are represented as `@name/relative/path` in snapshot
keys and traversal results. This prevents two roots that contain the same
relative filename from sharing snapshot rows. The default root retains its
historical relative representation for compatibility, except paths beginning
with `@` are qualified with their root name so they cannot be confused with
root aliases. Discovery, bulk, and Git `root` selectors additionally accept `.` and
absolute paths inside a configured root, including subdirectories. Other
internal `root` selectors use exact-name lookup. A single-root configuration
treats an unknown `@prefix` in a user-supplied file path as an ordinary
filename; multi-root configurations fail unknown aliases closed.

Workspace snapshots enumerate every configured root at creation time and
store the qualified path/hash pairs as one manifest. Restore is still
per-file best effort, and an entry whose root is no longer configured is
reported as an individual failure.

Runtime root expansion has two authorization gates plus an approval-binding
check:

- `turboedit__add_root` is registered for every server, but the tool layer
  rejects calls unless the operator supplied `--allow-runtime-roots`.
- When enabled, `McpTools::elicit_add_root` asks the MCP user to approve a
  supplied absolute path or enter one when none was supplied. Supplied paths
  are canonicalized before the prompt so the user approves the actual
  destination. User-entered paths get a second canonical confirmation.
- `RootResolver::add_approved` verifies that the approved canonical directory
  has not been replaced or redirected before inserting it into the registry.
  Runtime additions are in-memory only.

The tool layer rejects relative runtime paths. The resolver canonicalizes the
approved directory, rejects files and inaccessible paths, and adds it to the
in-memory registry. Runtime additions do not alter CLI configuration or
survive a restart.
`turboedit__workspace` with `command: "roots"` exposes the resulting names, canonical paths, and
default marker.

## Edit Pipeline

`FileTools::edit_file` performs the following steps:

1. Resolve and authorize the path against the selected filesystem root.
2. Enforce the configured file-size limit and read UTF-8 content.
3. Verify `expected_hash` when supplied.
4. Parse SEARCH/REPLACE blocks.
5. Run matching and application once inside `spawn_blocking`; the configured
   edit timeout bounds the caller's wait.
6. Return a diff preview for `dry_run`, or atomically write the exact
   validated content for a real edit.

`insert_lines` shares the same resolve/hash/atomic-write pipeline but inserts
before a 1-indexed line instead of searching for content. `write_file`
reads the destination first so `dry_run` can return a diff; real overwrites
save the previous content through the snapshot store and return its hash for
`rollback`.

Text mutations use the same atomic-write helper:
content is written to a unique temporary sibling, flushed and synced, then
renamed over the destination, followed by syncing the parent directory on
Unix. Existing permissions are copied to the temporary file. The helper
removes its temporary file on failure and never exposes a partially written
destination.

The core matching cascade is:

1. Exact byte match.
2. Indentation-normalized match (adjusting replacement lines by the matched
   leading-whitespace delta while preserving relative indentation).
3. Whitespace-normalized match.
4. Similarity-based fuzzy match accelerated by an exact character-frequency
   Levenshtein lower bound before invoking `strsim::levenshtein`.

Single-file and multi-file substring search share a linear-time
`find_matches_in_content` scanner, and duplicate detection skips unique file
sizes before streaming BLAKE3 hashes. Toolchain version probes in `env_info`
run concurrently via `tokio::task::JoinSet`.

Every fallback reports its strategy and warnings. Multiple equally good
fallback matches produce `AmbiguousMatch`; the engine does not silently pick
the first. Match positions remain byte-accurate across CRLF and Unicode
boundaries, and replacement line endings follow the file's dominant style.

## Snapshots And Concurrency

Configuration lives in `~/.turboedit/profiles/config/`. The sibling `db/`
directory holds one SQLite store per BLAKE3 hash of the serialized startup
root list. The list records aliases, canonical paths and the default root.
The profile name and access mode do not affect the key. Read-only sessions
never initialize a store.

A short registry lock serializes database registration and cleanup. A
shared lock on `roots.json` lives through the last cloned SQLite handle.
Cleanup requires an exclusive lock, matching root metadata, missing workspace
directories and an expired inactivity interval. Only recognized files are
eligible for explicit removal.

- File snapshots are content-addressed by the core NFC-normalized SHA-256
  hash. Their lookup key is a root-qualified path for non-default roots.
- Mutating file tools also index old/new content hashes in a separate
  `content_versions` table (or in-memory equivalent). `rollback`,
  `diff_versions`, and `merge_file` resolve those hashes without adding
  entries to the explicit snapshot list. SQLite expiration applies the same
  age, per-file, and total limits to each table independently.
- Persistent snapshots use SQLite. Workspace snapshot creation writes all
  entries in one transaction and repeated identical snapshots update their
  label atomically. Expiration never deletes file snapshots referenced by a
  workspace snapshot.
- Snapshot lookup distinguishes a missing row (`SnapshotNotFound`) from a
  database failure. Rollback and `diff_versions` propagate database errors
  instead of silently falling back to a different store.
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
- `json_merge` uses `json_patch::merge`, implementing RFC 7396. Stringified
  object/array updates are decoded first; scalar updates are rejected.

## Security Boundaries

- Every configured root is an independent canonical path-confinement
  boundary. Existing ancestors are checked so symlinks cannot redirect writes
  outside the selected root. Absolute paths select the most specific
  containing root.
- Broken symlink targets are rejected for writes rather than followed.
  Delete and rename operate on the link entry itself, never its target.
- File size and traversal depth limits bound resource use.
- Process execution uses an allow/deny policy and can elicit approval through
  the MCP client. It does not invoke a shell unless the caller explicitly
  asks for one as the command. This is policy enforcement, not a sandbox:
  allowlisted interpreters and build tools can still execute arbitrary code.
- Process stdin is written concurrently with stdout/stderr draining to avoid
  pipe deadlocks when a child both consumes input and emits large output.
  Git and exec share bounded output capture. Their deadlines include waiting
  for all pipes to close. Timeout terminates the direct child only.
- Git write operations are separately policy-gated; read-only git commands
  remain prompt-free.
- Runtime root expansion requires both operator opt-in and MCP user
  elicitation. It is disabled for direct CLI tool dispatch and is never
  inferred from client requests alone.

## Observability And Health

Tracing writes to stderr in text or JSON format (`--log-format text|json` /
`TURBOEDIT_LOG_FORMAT`). Optional OTLP export is available with the `otlp`
feature, while `--enable-metrics` installs a local meter provider when OTLP is
not compiled in.

`health_check` reports:

- `healthy` or `degraded` status;
- snapshot store type and any in-memory fallback reason;
- configured roots and the default-root marker;
- metrics availability;
- effective size/depth/rate-limit/edit-timeout configuration;
- capabilities that are actually enabled;
- a snapshot of the active permission policy.

## Transports

- stdio via `run_stdio()`;
- HTTP via TurboMCP's `Http` transport;
- HTTP plus WebSocket at `/ws` via `WebSocketConfig`.

HTTP and WebSocket do not enable TurboMCP's optional authentication layer.
The default bind address is loopback; network deployments need an
authenticated TLS reverse proxy.

TCP and Unix-socket transports are not exposed by this server.
