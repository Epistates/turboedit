# TurboEdit

**LLM-optimized file editing MCP server with SEARCH/REPLACE blocks**

TurboEdit is a general-purpose file editing MCP (Model Context Protocol) server that provides intelligent file operations optimized for Large Language Models.

## 🎯 Key Features

### 1. **LLM-Optimized SEARCH/REPLACE Editing** (The Crown Jewel 👑)

Instead of rewriting entire files, LLMs can use precise SEARCH/REPLACE blocks with git merge conflict syntax:

```
<<<<<<< SEARCH
old content to find
=======
new content to replace with
>>>>>>> REPLACE
```

**Why this is revolutionary:**
- **Reduces token usage** - Only send the parts that change
- **Reduces errors** - LLMs can't accidentally omit large chunks of code
- **Familiar syntax** - LLMs know git merge conflict syntax from training data
- **Ambiguity detection** - Fails on multiple matches, requires unique search text
- **SIMD-accelerated** - Ultra-fast string search with stringzilla
- **Industry-standard libraries** - Uses best-in-class Rust libraries:
  - `ropey` for efficient text representation
  - `stringzilla` for SIMD string search
  - `similar` for diff generation and 3-way merge
  - `strsim` for fuzzy matching (Levenshtein, Jaro-Winkler)
  - `diffy` for unified diff parsing
  - `rusqlite` for persistent snapshot storage
  - `gix` for git integration

### 2. **Hash-Based Conflict Detection**

- SHA-256 hashing with Unicode NFC normalization
- Detect concurrent modifications
- Prevent lost updates

### 3. **StandardResponse Pattern**

LLM-friendly response envelope:

```json
{
  "operation": "edit_file",
  "success": true,
  "data": { /* actual result */ },
  "took_ms": 42,
  "warnings": ["Block 1 used indentation-preserving matching"],
  "next_steps": ["read_file"],
  "meta": {}
}
```

### 4. **Comprehensive File Operations**

- `read_file` - Read with hash for conflict detection
- `write_file` - Write with automatic directory creation
- `edit_file` - SEARCH/REPLACE blocks with dry-run preview
- `delete_file` - Delete with existence checks
- `move_file` - Move/rename with path creation
- `copy_file` - Copy with path creation
- `list_directory` - List directory contents
- `create_directory` - Create with parents
- `exists`, `is_file`, `is_directory` - Path checks

### 5. **Path Traversal Protection**

All operations are scoped to a working directory with automatic canonicalization and security checks.
### 6. **Semantic Code Analysis** (NEW in v0.2.0)

- **Tree-sitter integration** for AST-aware code analysis
- Identify functions, classes, structs, and methods with precision
- Support for Rust, Python, JS/TS, Go, C#, C++, and Java
- Returns 1-based line ranges for easy navigation

## 📦 Installation

```bash
# Clone repository
git clone https://github.com/epistates/turboedit.git
cd turboedit

# Build
cargo build --release

# Install
cargo install --path crates/turboedit-server
```

## 🚀 Usage

### As MCP Server (STDIO) - Recommended for IDEs

```bash
turboedit --transport stdio --working-dir /path/to/project
```

### As Network Server (SOTA v3)

TurboEdit v0.2.0 uses **TurboMCP v3**, enabling high-performance network transports:

```bash
# HTTP server
turboedit --transport http --port 3000 --working-dir /path/to/project

# WebSocket server
turboedit --transport websocket --port 3000 --working-dir /path/to/project
```

## 🛠️ MCP Tools

### `read_file`
...
### `edit_file`
...
### `semantic_search(path)` (NEW)

Analyze code structure using tree-sitter.

**Parameters:**
- `path` (string) - Relative or absolute path to file

**Returns:**
```json
{
  "path": "src/main.rs",
  "extension": "rs",
  "items": [
    {
      "name": "main",
      "kind": "function_item",
      "start_line": 10,
      "end_line": 15
    }
  ],
  "count": 1
}
```

### Other Tools
...
- `git_status()` - Get repository status using native `gix` status API
- `health_check()` - Get server health and configuration

- `path` (string) - Relative or absolute path to file

**Returns:**
```json
{
  "path": "src/main.rs",
  "content": "...",
  "hash": "a1b2c3...",
  "size": 1234
}
```

### `edit_file`

Apply SEARCH/REPLACE blocks to a file.

**Parameters:**
- `path` (string) - Relative or absolute path to file
- `edits` (string) - SEARCH/REPLACE blocks in git merge conflict format
- `expected_hash` (string, optional) - Hash from previous `read_file` for conflict detection
- `dry_run` (boolean, optional) - Preview changes without applying

**Example:**

```javascript
await edit_file({
  path: "src/main.rs",
  edits: `
<<<<<<< SEARCH
println!("Hello, world!");
=======
println!("Hello, TurboEdit!");
>>>>>>> REPLACE
`,
  expected_hash: "a1b2c3...",
  dry_run: false
});
```

**Returns:**
```json
{
  "success": true,
  "old_hash": "a1b2c3...",
  "new_hash": "d4e5f6...",
  "blocks_applied": 1,
  "total_blocks": 1,
  "warnings": [],
  "diff_preview": null
}
```

### Other Tools

- `write_file(path, content)` - Write file
- `delete_file(path)` - Delete file
- `move_file(from, to)` - Move/rename file
- `copy_file(from, to)` - Copy file
- `list_directory(path)` - List directory
- `create_directory(path)` - Create directory
- `exists(path)` - Check if path exists
- `is_file(path)` - Check if path is file
- `is_directory(path)` - Check if path is directory

## 🎯 Design Philosophy

TurboEdit is built on industry-standard Rust libraries and is specifically designed to work well with LLMs:

1. **No Custom Implementations** - Uses best-in-class Rust libraries throughout
2. **Reduce LLM Laziness** - SEARCH/REPLACE blocks prevent LLMs from saying "... rest of file unchanged"
3. **Fail on Ambiguity** - Detects multiple matches and requires unique search text (aider behavior)
4. **Optimize Token Usage** - Only send changed portions, not entire files
5. **Provide Context** - StandardResponse pattern includes next_steps suggestions
6. **Ensure Safety** - Path traversal protection and hash-based conflict detection
7. **Enable Rollback** - History tracking without interfering with `.git` directories

## 🏗️ Architecture

```
turboedit/
├── crates/
│   ├── turboedit-core/      # Edit engine using best-in-class libraries
│   │                        # - ropey (text rope), stringzilla (SIMD search)
│   │                        # - similar (diff), imbl (snapshots/rollback)
│   ├── turboedit-tools/     # FileTools, StandardResponse, edit integration
│   └── turboedit-server/    # MCP server implementation
│       ├── src/
│       │   ├── lib.rs
│       │   ├── tools.rs     # MCP tool definitions
│       │   └── bin/main.rs  # CLI entry point
├── ARCHITECTURE.md          # Detailed architecture documentation
```

### Core Libraries Used

- **ropey** - Efficient text rope data structure (used by Helix editor)
- **stringzilla** - SIMD-accelerated string search for ambiguity detection
- **similar** - Industry-standard diff generation and 3-way merge
- **strsim** - Fuzzy string matching (Levenshtein distance, Jaro-Winkler)
- **diffy** - Unified diff parsing and patch application
- **rusqlite** - Persistent snapshot storage with SQLite
- **gix** - Native git integration for status and repository detection
- **blake3** - Fast cryptographic hashing for content addressing

## 🧪 Testing

```bash
cargo test
```

## 📊 Performance

- **read_file**: <10ms typical
- **write_file**: <50ms typical
- **edit_file**: <30ms typical (more efficient than read+write for small edits)
- **Path operations**: <20ms typical

## 🔒 Security

- **Path traversal protection**: All paths are canonicalized and checked against working directory
- **Hash-based conflict detection**: Prevents lost updates from concurrent modifications
- **No arbitrary code execution**: Pure file operations only

## 🙏 Credits

Inspired by:
- **aider** - SEARCH/REPLACE block format and ambiguity detection approach
- **Helix editor** - Uses ropey for efficient text representation
- **Google** - Uses dissimilar (diff-match-patch algorithm)
- **TurboMCP** - High-performance MCP protocol implementation

Built with best-in-class Rust libraries - **no custom implementations**.

## 📝 License

MIT

## 🤝 Contributing

Contributions welcome! This is a general-purpose extraction from turbo-vault, designed to be reusable across any project that needs LLM-optimized file editing.

1. Fork the repository
2. Create a feature branch
3. Make your changes
4. Add tests
5. Submit a pull request

## 📚 Related Projects

- [turbo-vault](https://github.com/yourusername/turbo-vault) - Obsidian vault MCP server (parent project)
- [TurboMCP](https://github.com/ggml-mcp/turbomcp) - High-performance MCP implementation
- [aider](https://github.com/paul-gauthier/aider) - AI pair programming tool (inspiration)
