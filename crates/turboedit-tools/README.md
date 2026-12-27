# turboedit-tools

Use this Rust library to read and edit files under configured filesystem
roots. It also provides search, syntax-aware symbol lookup, snapshots,
Git operations and command execution. For in-memory text editing alone,
use `turboedit-core`.

## Read a file without opening a snapshot database

Add `turboedit-tools = "0.5"` to your dependencies. Call the following
function from a Tokio runtime with the project directory as its argument.

```rust
use std::path::Path;
use turboedit_tools::{AccessMode, FileTools, RootResolver};

async fn read_readme(project: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let roots = RootResolver::single(project).with_access(AccessMode::ReadOnly);
    let files = FileTools::with_resolver(roots, Default::default());
    Ok(files.read_file("README.md").await?)
}
```

For multiple directories, pass a list of `NamedRoot` values and an optional
default alias to `RootResolver::new`. A path like `@docs/README.md` selects
the docs root. Unqualified paths use the default root.

## Choose permissions before constructing the tools

- `ReadOnly` permits reads and previews. It disables snapshot storage.
- `ReadWrite` adds file mutations and snapshots. Both modes block Git and
  command execution.
- `AllowAll` permits Git and commands without approval. Processes can
  access resources outside the configured roots.

An explicit mode disables runtime root additions. Without a mode,
`FileTools::new` permits writes. Use `McpTools::with_policy` to configure
approval rules for the dispatch layer when no explicit mode is set.

Writable workspaces normally store SQLite history under
`~/.turboedit/profiles/db/`. If opening the database fails, file snapshots
fall back to memory and workspace snapshots are unavailable. Check
`McpTools::health_check` before relying on persistent history.

See the [workspace guide](https://github.com/epistates/turboedit#filesystem-roots)
for path resolution, tool options and recovery procedures.

## License

Copyright (c) 2026 Epistates, Inc. Licensed under MIT or Apache-2.0, at your option.
