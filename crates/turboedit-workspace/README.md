# turboedit-workspace

Restore regular files on macOS and Linux from a caller-owned content store.
The synchronous Rust API has no MCP, process runner, SQLite or audit service
dependency. Run the [external CAS example](examples/external_cas.rs) from the
repository root with `cargo run -p turboedit-workspace --example external_cas`.

## Choosing a mode

| API | Use case | Visibility |
| --- | --- | --- |
| `Workspace` | Edit a directory in place, including an existing checkout | Readers can see individual changes during a commit. |
| `GenerationStore` | Publish complete versions to readers you control | A single `ReadView` sees one version across all reads, including during recovery. |

## Publishing a generation

Run the [generation example](examples/generations.rs) with
`cargo run -p turboedit-workspace --example generations`.

1. Call `GenerationStore::create` with a new directory path under a trusted
   parent. This creates a private store with an empty tree. Seed the first
   generation with writes from your CAS. Use `GenerationStore::open` on restart.
2. Call `store.read()` once per scan or job. Hold the returned `ReadView`
   until the last read finishes. Use `store.current_generation()` for a
   lock-free snapshot of the published generation ID and digest. Use
   `view.capture` for confined reads. For a trusted read-only subprocess, use
   `view.path()` and keep the view alive until the process exits. Taking a
   fresh view per file can mix versions.
3. Pass that view, an operation ID, edits, a CAS reader and a `ForkBackend`
   to `store.prepare`. The store forks the tree privately, checks it against
   the published digest, applies the edits and syncs a prepared receipt.
   Existing readers continue to use the published tree.
4. After authorizing publication, call `store.commit(id)`. A stale base is
   rejected. The store verifies the base and candidate, records publication
   intent, atomically replaces `CURRENT` and syncs the directory before
   finalizing the receipt. New readers can already see the new tree if a
   crash happens between replacing the pointer and finalizing the receipt.
5. After a failure check `pending_publication()` and call `recover(id)` for
   the returned operation. Recovery completes the swap or finalizes the
   receipt if the swap already happened. It never republishes a retired tree.
   Use the caller's audit log to reconcile completed operations by ID.
6. Call `prune(id)` to release a superseded tree. A reader lease makes this
   return `WouldBlock`. Retry after the last reader exits. Receipts remain
   available. Use `abandon(id)` for unpublished candidates, including failed
   or stale preparations. IDs stay reserved.

Published trees are immutable by agreement. The store does not sandbox
processes or revoke filesystem write permissions. Keep its path stable,
use only this API to write, and give jobs that need to modify files a
separate writable workspace. A store does not change the behavior of a
separate checkout or existing in-place readers.

`NativeFork` tries APFS file cloning on macOS and FICLONE on Linux, with
a streaming fallback where unsupported. `StreamCopy` always copies.
Custom backends must create independent files and preserve source bytes.
The library restores modes and checks the tree using BLAKE3 over framed
names, types, modes and content digests. Copy-on-write saves storage, but
verification still reads whole trees. Budget space for a full copy when
reflinks are unavailable. The store requires local advisory locks, atomic
rename and directory sync.

## Restoring in place

1. Open existing workspace and journal directories with `Workspace::open`.
   Give each workspace its own trusted, private journal outside the workspace
   on the same local filesystem. Use physical directory paths, including
   ancestors. Each component is opened relative to a directory handle with
   symlink following disabled. The filesystem must support exclusive rename
   and directory sync.
2. Call `capture(path, include, sink)` for each path selected by your scanner.
   Only publish bytes from the sink for `Captured(State)`. A failed read may
   leave partial bytes. Record `Excluded`, `Failed` and `Absent` separately.
   A scan that never visited a path says nothing about its existence.
3. Allocate a fresh operation ID in your audit log. Pass `prepare` explicit
   edits and a function that returns a reader for each requested BLAKE3
   digest. Writes require an expected digest or absence. Only an explicit
   `Edit::Remove` with a matching digest removes a file. Hashes cover the
   exact bytes, including invalid UTF-8, NULs and line endings. Preparation
   verifies and syncs the payloads and manifest before returning.
4. Record authorization in your log, then call `commit(id)`. The library
   checks the preconditions again, records commit intent, creates any missing
   directories and applies the changes. Append the returned before/after
   states to your log once per ID. The caller owns audit deduplication.
5. After interruption, reopen the same directories and call `recover(id)`
   before starting overlapping work. Recovery needs no CAS access.

| Status | Meaning and action |
| --- | --- |
| Unprepared | No published plan. An interrupted preparation may leave staging files. Retry with a new ID. |
| Prepared | No commit intent. Recovery leaves the workspace untouched. Call commit only if authorized. |
| Committing | Recovery resumes the batch and verifies every result. If blocked, preserve the journal, resolve the conflict or free space and retry. |
| Committed | The receipt describes the verified state at commit time. Replays return that receipt and leave subsequent edits alone. |

After an error use `status(id)` to inspect the phase without replaying.
Use `abandon(id)` to discard an `Unprepared` or `Prepared` operation cleanly
while keeping its ID reserved; `Committing` and `Committed` operations are
rejected.
Operation directories use the lowercase BLAKE3 hex digest of the ID. Keep
receipts until the audit log is reconciled. Retiring a completed or abandoned
preparation is the caller's responsibility. Never remove a committing journal.

## File and path limits

Paths are clean relative UTF-8 strings. Use one spelling per file, including
on case-insensitive filesystems. File contents can be arbitrary bytes.
Multiply linked files and symlinks are rejected. Captures include Unix mode
bits. Writes accept owner-readable permissions through 0777 so recovery can
reopen and verify the file. Ownership, ACLs, special bits and extended
attributes are outside the write contract.

## In-place concurrency

Journal and generation-store writers retry a busy advisory lock for up to two
seconds before returning `WouldBlock`. This tolerates a short-lived duplicate
lock descriptor inherited by a child process before exec. Other lock errors
return immediately. `prune` still checks reader leases without waiting.
Coordinate other writers
and keep the directory tree and mount points stable. Open directory handles
stay attached to their inodes even if moved. The library checks identities
and digests, but cannot isolate a workspace from unrelated writers with
open descriptors. Capture provides per-file results, not a point-in-time tree.

Commit rolls forward. Readers may observe a partial batch or a temporarily
missing destination while the old inode is held in the journal. Exclusive
renames prevent overwriting a competing creator. A conflicting replacement
can block recovery. Inspect both the workspace and journal before resolving
such a conflict. Backups are removed only after the committed receipt is
synced. Durability depends on the filesystem honoring sync and rename.

## License

Copyright (c) 2026 Epistates, Inc. Licensed under MIT or Apache-2.0, at your option.
See [the repository license files](https://github.com/epistates/turboedit#license).
