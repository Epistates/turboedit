# turboedit-server

This crate builds `turboedit`, a direct CLI and Model Context Protocol
server for editing, searching and inspecting projects. Rust applications
can also import `turboedit_server::TurboEditServer`.

## Try it from a checkout

Run these commands at the repository root with Rust 1.101 or newer and a
C compiler for SQLite.

```bash
cargo install --locked --path crates/turboedit-server
turboedit --access read-only read README.md
turboedit list-tools --format pretty
```

The default MCP catalog groups 65 operations into 19 tools with explicit
MCP `ToolAnnotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`,
`openWorldHint`). Use `list-tools --legacy-tools` to inspect the individual
operations and `serve --legacy-tools` to expose them to older clients. Logs
write to stderr and support `--log-format text|json` (`TURBOEDIT_LOG_FORMAT`).

## Connect a client

From the project directory, save a read-only profile and print a Codex
configuration entry.

```bash
turboedit profile create docs .
turboedit --profile docs get-policy
turboedit mcp config docs --client codex
```

Merge the entry into `~/.codex/config.toml` and restart the client. Pass
`--client vscode` for VS Code `servers` JSON, `--client claude-code` for
`claude mcp add` commands, or omit `--client` for generic `mcpServers` JSON.
The client launches `turboedit serve --transport stdio --profile docs`.

To permit edits and snapshots, run `turboedit profile set-access docs read-write`
and restart the server. Both restricted modes block Git and commands.
Reserve `allow-all` for trusted projects and clients because processes
run with the server user's permissions.

The [operator guide](https://github.com/epistates/turboedit#running-the-server)
covers HTTP, WebSocket and stdio. See the
[tool catalog](https://github.com/epistates/turboedit#mcp-tools) for
operation names and examples.

## License

Copyright (c) 2026 Epistates, Inc. Licensed under MIT or Apache-2.0, at your option.
