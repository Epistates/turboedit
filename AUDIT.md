# TurboEdit review, December 2026

This review covers the local working tree, including pending changes, on
macOS. The intended use is one trusted developer running a local MCP server.
The review followed the Go project feedback through tool discovery, transport,
policy, execution, filesystem changes and recovery. It does not certify
production readiness or provide a complete security assessment.

## Local model reports

| Report | Evidence and current behavior |
| --- | --- |
| JSON merge replaced an object with a string | The working tree already decoded stringified patches. The stdio regression merges a stringified object, verifies the file and rolls back. Invalid scalar patches preserve the file and report failure in both response layers. |
| Clients stringify nested options | The binary accepted native objects and encoded strings. The stdio test exercises both. The catalog exposes top-level bulk preview flags. A true preview flag takes precedence over a false flag. |
| Git rejected dot or absolute paths | Git wrappers now share selector resolution with discovery. Tests cover nested directories, unknown names, staged files, dotfiles and branch-range diffs. |
| Snapshot hashes were inconsistent | The checkout already contained a separate version index. Tests cover mutation hashes across diff, patch, merge and rollback. Keep explicit snapshots for important checkpoints. Version indexing is best effort. |
| Bulk safety was hard to verify | A planned operation uses a sorted, capped list through approval and execution. Move conflicts fail planning. A failed requested snapshot prevents that file's operation. Separate preview and execution calls can see different files. |
| Command behavior was unclear | The catalog explains working directory and arguments. Real Go builds, vet and race tests passed through MCP using a temporary source copy. The test server needed permission to open a loopback port. |

## Verification

The workspace tests include core matching, path confinement, snapshot storage,
policy, subprocess I/O, semantic queries, CLI discovery and a real stdio client.
Repeat the principal checks from the repository root.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo clippy --workspace --all-targets --no-default-features --locked -- -D warnings
cargo test --workspace --all-targets --all-features --locked
cargo test --workspace --doc --all-features --locked
cargo audit
```

## Remaining deployment risks

1. **Isolation.** The normal command allowlist includes interpreters and build
   tools. Use a dedicated low-privilege runner with a disposable checkout,
   minimal environment and no mounted credentials. Use strict policy for
   editing sessions. Git reads, toolchain version checks and individual file
   mutations remain available. Keep network transports behind authentication
   and TLS. This review exercised stdio only.
2. **Conflicting writes.** Atomic rename protects readers from partial text.
   The hash comparison and write are separate operations. Avoid sharing one
   checkout across writers. A stronger guarantee requires coordination across
   clients and filesystem operations that enforce the intended preconditions.
3. **Recovery and retention.** Review tracked database sidecars in any projects
   used with older builds. Ignore rules do not remove Git history. SQLite
   cleanup is periodic, the memory fallback lacks an equivalent retention
   budget, and workspace manifests pin rows. Monitor storage and verify backups.
4. **Resource limits.** Git and exec capture bounded output. Child deadlines
   do not terminate a whole process tree. Directory walks can still collect
   large result sets before batch limits apply. Exercise large repositories,
   concurrent edits, disk-full conditions and cancellation under OS quotas.
5. **Release coverage.** Run the cross-platform CI matrix, network transport
   integration tests, and compatibility checks with the actual local model
   clients before wider deployment. A clean dependency advisory scan covers
   known advisories only.
