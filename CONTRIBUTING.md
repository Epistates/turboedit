# Contributing to TurboEdit

## Development setup

TurboEdit requires Rust 1.101 or newer. Clone the repository and build the
workspace; TurboMCP is resolved from crates.io, so no sibling checkout is
needed.

```bash
git clone https://github.com/epistates/turboedit.git
cd turboedit
cargo build --workspace --locked
```

## Validation

Run the same checks used for release validation before opening a pull
request:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-targets --all-features
cargo test --workspace --doc --all-features
```

Add tests for behavior changes. Security-sensitive path handling, snapshot
storage, and process execution changes need regression tests that exercise
the failure mode, not only the success path.

## Change guidelines

- Keep MCP handlers thin. Shared behavior belongs in `turboedit-tools` so the
  direct CLI and MCP server use the same implementation.
- Preserve the public tool names and response shapes unless the change is
  intentionally versioned. The CLI test compares `list-tools` with the
  registered server catalog.
- Do not silently fall back to a less safe or less durable behavior. Surface
  typed errors and report degraded state through `health_check`.
- Do not add a new dependency for a small, well-understood operation. If a
  dependency is warranted, justify it in the pull request.
- Update README, ARCHITECTURE, and crate-level docs when behavior or
  operational requirements change.

## Pull requests

Use a focused branch and a conventional, imperative commit subject. Describe
the behavior change, security impact, and validation performed. Keep
unrelated refactors out of the same pull request.

By contributing, you agree that your contributions are licensed under the
repository's dual-license terms (MIT OR Apache-2.0).
