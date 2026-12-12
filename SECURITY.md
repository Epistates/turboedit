# Security Policy

## Supported versions

Security fixes target the current `0.4.x` release line. TurboEdit is
pre-1.0 software; review the changelog and test upgrades before deploying a
new version.

## Reporting a vulnerability

Report suspected vulnerabilities privately through the repository's GitHub
Security Advisories page:

<https://github.com/epistates/turboedit/security/advisories>

Include the affected version, operating system, transport, a minimal
reproduction, and the impact you observed. Do not open a public issue for a
suspected vulnerability. You should receive an acknowledgement within five
business days. Please allow time for a fix and coordinated disclosure before
publishing details.

## Security model

TurboEdit gives an MCP client scoped access to one or more configured
filesystem roots and explicitly enabled developer tools. The primary security
boundary combines canonical roots, the selected access mode and the process
policy. Clients can read every configured root and can modify files unless
the server runs with read-only access.

### What TurboEdit protects against

- **Client approval overriding project access** — a read-only server rejects
  file mutations before they reach disk and never opens snapshot storage.
  Both read-only and read-write modes disable Git, process execution and
  toolchain probes. Profiles are loaded on launch. Restart each server
  to apply a policy change.
- **Root escapes** — paths are lexically normalized and canonicalized,
  including the nearest existing ancestor for new files. Symlink chains that
  resolve outside the selected root are rejected. Broken symlinks are
  rejected for writes instead of being followed on a later operation.
  Absolute paths must fall inside a configured root; nested roots use the
  most specific match.
- **Symlink-target deletion or rename** — delete and rename resolve the
  parent directory but not the final component, so the operation affects the
  link itself.
- **Partial writes** — write, edit, JSON, patch, merge, and rollback paths
  persist through a temporary sibling, `flush`/`sync_all`, and atomic rename.
  Existing permissions are preserved. Readers see either complete version.
- **Stale edits** — `expected_hash` provides optimistic concurrency using
  SHA-256 over NFC-normalized UTF-8.
- **Resource exhaustion from normal use** — file size, batch size, traversal
  depth, rate, output, and timeout limits are enforced. Edit matching runs in
  a blocking task with a caller-side timeout.
- **Silent fallback** — ambiguous edit matches, snapshot database failures,
  and degraded snapshot storage are reported rather than hidden.
- **Snapshot disclosure by permissive local modes** — on Unix the snapshot
  directory is restricted to `0700` and the database to `0600`.
- **Silent runtime root expansion** — runtime additions require the operator
  to enable `--allow-runtime-roots` and the user to accept an MCP
  elicitation that identifies the canonical destination. Approval is bound to
  that canonical path, additions are in-memory only, and they are visible
  through `turboedit__workspace` with `command: "roots"` and `turboedit__system` with `command: "health"`.
- **Root-selector fallback** — discovery, bulk, and Git tools validate explicit
  selectors against configured roots. Unknown names fail. The selector `.`
  refers to the configured default root.

### What TurboEdit does not protect against

- **Concurrent modification by other writers** — path checks and bulk move
  collision checks happen before filesystem operations. Another writer can
  change entries in between. Use isolated workspaces for concurrent jobs.
  An expected hash checks the content read at the start of an edit.
- **Process descendants** — timeouts cover child I/O and stop the immediate
  child. Use an OS supervisor to enforce limits on an entire process tree.
- **Repository scope** — Git can discover a repository above the selected
  working directory. Use a dedicated checkout and trusted Git configuration.

- **A malicious or compromised MCP client** — a client can use
  any access granted to it, including through other servers or local tools.
  Avoid exposing overlapping projects with different permissions.
  An `allow-all` process can reach outside the project and modify profile
  files with the operator's privileges. Choose roots as carefully as you
  would choose a shell's current directory. Runtime root requests do not
  change this: approval must come from the user, not the client.
- **Allowlisted process execution** — interpreters, package managers, and
  build tools can execute arbitrary code and access the network. The policy
  is an approval mechanism, not a sandbox. Use OS-level isolation for
  untrusted workloads.
- **Unauthenticated network access** — HTTP and WebSocket transports do not
  add authentication or TLS. Bind to loopback or put TurboEdit behind an
  authenticated TLS proxy. `--auto-approve` is unsafe on a shared listener.
- **A malicious local user or administrator** — TurboEdit does not defend
  against another process running with the same OS privileges, tampering
  with `~/.turboedit/profiles/`, or modifying the binary.
- **Secrets readable by the client** — files in every configured root,
  command output, and environment values explicitly passed to `exec` can be
  returned to the MCP client. `env_info` uses a curated subset, but `exec`
  inherits the server environment by design.

## Operational guidance

- Configure the minimum set of roots required for the task. Each root is an
  independent trust boundary; avoid home directories and filesystem roots.
  Prefer repeatable `--root NAME=PATH` arguments over runtime expansion for
  durable deployments.
- Leave `--allow-runtime-roots` disabled unless interactive expansion is
  required. Runtime paths must be absolute; review the requested name and
  canonical destination in the elicitation prompt. Approvals last only for
  the process lifetime.
- Keep `--auto-approve` off for interactive and untrusted clients. Elicit
  unknown process actions and review the full command and arguments.
- Treat the default allowlist as a convenience for a single-user developer
  workstation, not as a production sandbox.
- Use `--strict-policy` to deny `exec`, Git writes, and bulk moves and deletes
  while keeping file editing and previews. Individual file deletes and edits
  remain available. Run untrusted builds in a separate isolated environment.
- Keep `~/.turboedit/profiles/` private and outside exposed roots. A database
  contains file contents that can outlive a project. Review `turboedit cleanup`
  before using `--apply`, particularly when a volume is offline.
- Earlier versions stored snapshots in each project. Keep those legacy
  `.turboedit/` directories out of version control and protect their journals.
- Put HTTP deployments behind authentication, TLS, request-size limits, and
  appropriate network policy.
- Review workspace-restore results. Workspace restore is per-file best effort
  and reports failures; it is not a database-style atomic rollback. Snapshot
  rows from a root that is no longer configured cannot be restored until that
  root is configured again.
