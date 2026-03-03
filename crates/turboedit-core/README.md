# turboedit-core

[![Crates.io](https://img.shields.io/crates/v/turboedit-core)](https://crates.io/crates/turboedit-core)
[![Docs.rs](https://docs.rs/turboedit-core/badge.svg)](https://docs.rs/turboedit-core)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)

**LLM-optimized SEARCH/REPLACE edit engine with intelligent fuzzy matching and core error handling.**

TurboEdit Core is the foundation of the TurboEdit MCP server, providing a robust file editing system specifically designed for LLM interactions. It reduces hallucinations and improves reliability by using proven patterns from tools like [aider](https://github.com/paul-gauthier/aider).

## Features

### 🎯 Core Editing Engine
- **Git merge conflict syntax** for SEARCH/REPLACE blocks - familiar to LLMs from training data
- **4-tier fuzzy matching cascade**:
  1. Exact match (fastest)
  2. Whitespace-insensitive matching
  3. Indentation-preserving matching
  4. Fuzzy Levenshtein distance matching
- **Hash-based conflict detection** with SHA-256 for safe atomic operations
- **Dry-run mode** with diff preview before committing changes
- **Unicode normalization** (NFC) for consistent hashing

### ⚡ Error Handling
- Comprehensive error types with clear error messages
- Path traversal protection for security
- Detailed parse error reporting
- Hash mismatch detection for conflict prevention

## Installation

Add to your `Cargo.toml`:

```toml
[dependencies]
turboedit-core = "0.1"
```

## Quick Start

### Basic Usage

```rust
use turboedit_core::{EditEngine, SearchReplaceBlock};

let engine = EditEngine::new();
let content = "Hello world";

let edits = r#"<<<<<<< SEARCH
Hello world
=======
Hello universe
>>>>>>> REPLACE"#;

let blocks = engine.parse_blocks(edits)?;
let (modified_content, warnings) = engine.apply_blocks(content, &blocks)?;

assert_eq!(modified_content, "Hello universe");
```

### With Full Metadata

```rust
use turboedit_core::{EditEngine, SearchReplaceBlock};

let engine = EditEngine::new();
let content = "Original file content";

let blocks = engine.parse_blocks(search_replace_input)?;
let result = engine.apply_edits(content, &blocks, false)?;

println!("Success: {}", result.success);
println!("Blocks applied: {}/{}", result.blocks_applied, result.total_blocks);
println!("Old hash: {}", result.old_hash);
println!("New hash: {}", result.new_hash);
println!("Warnings: {:?}", result.warnings);
```

### Dry Run with Preview

```rust
// Dry run without modifying content
let result = engine.apply_edits(content, &blocks, true)?;

if result.success {
    println!("Preview of changes:\n{}", result.diff_preview.unwrap());
    // User confirms → apply for real
    let real_result = engine.apply_edits(content, &blocks, false)?;
}
```

### Fuzzy Matching in Action

```rust
// Content with different indentation
let content = "  def hello():\n    print('world')";

// Search without indentation - will match with warning
let blocks = engine.parse_blocks(r#"<<<<<<< SEARCH
def hello():
    print('world')
=======
def hello():
    print('universe')
>>>>>>> REPLACE"#)?;

let result = engine.apply_edits(content, &blocks, false)?;
assert!(!result.warnings.is_empty()); // Warns about fuzzy match used
assert!(result.success); // But still succeeds!
```

## SEARCH/REPLACE Format

The SEARCH/REPLACE format uses git merge conflict syntax that LLMs understand instinctively:

```text
<<<<<<< SEARCH
content to find (preserve indentation and exact text)
=======
replacement text (can be different length/structure)
>>>>>>> REPLACE
```

### Multiple Blocks

Chain multiple edits in a single string:

```text
<<<<<<< SEARCH
first pattern
=======
first replacement
>>>>>>> REPLACE
<<<<<<< SEARCH
second pattern
=======
second replacement
>>>>>>> REPLACE
```

Each block is applied sequentially, so later blocks see the effects of earlier ones.

## Configuration

### Custom Fuzzy Matching Behavior

```rust
use turboedit_core::{EditEngine, EditConfig};

let config = EditConfig {
    max_fuzzy_distance: 0.8,        // 80% similarity required
    allow_whitespace_flex: true,    // Allow flexible whitespace
    allow_indent_flex: true,        // Allow flexible indentation
    allow_fuzzy_match: true,        // Allow Levenshtein matching
};

let engine = EditEngine::with_config(config);
let result = engine.apply_edits(content, &blocks, false)?;
```

### Strict Mode (Exact Match Only)

```rust
let mut config = EditConfig::default();
config.allow_whitespace_flex = false;
config.allow_indent_flex = false;
config.allow_fuzzy_match = false;

let engine = EditEngine::with_config(config);
// Now only exact matches will work
```

## Hashing and Conflict Detection

TurboEdit uses SHA-256 hashing for safe, atomic operations:

```rust
use turboedit_core::compute_hash;

let content = "Some file content";
let hash = compute_hash(content);

// Later, verify file hasn't changed before applying edits
if compute_hash(&current_content) == hash {
    // Safe to apply - content matches original
    engine.apply_edits(&current_content, &blocks, false)?;
} else {
    // Conflict! File was modified since last hash
    return Err("File has been modified");
}
```

Unicode normalization is applied automatically (NFC), so:
- `café` (precomposed) and `cafe\u{0301}` (decomposed) produce the same hash
- Hashing is deterministic and consistent across platforms

## Error Types

### Core Error Enum

```rust
use turboedit_core::{Error, Result};

pub enum Error {
    Io(std::io::Error),
    ParseError { reason: String },
    PathTraversal(PathBuf),
    FileNotFound(PathBuf),
    HashMismatch { expected: String, actual: String },
    SearchNotFound(String),
    Other(String),
}
```

### Handling Errors

```rust
use turboedit_core::Error;

match engine.apply_blocks(content, &blocks) {
    Ok((new_content, warnings)) => {
        if !warnings.is_empty() {
            eprintln!("Warnings: {:?}", warnings);
        }
    }
    Err(Error::ParseError { reason }) => {
        eprintln!("Parse failed: {}", reason);
    }
    Err(Error::SearchNotFound(pattern)) => {
        eprintln!("Could not find: {}", pattern);
    }
    Err(e) => {
        eprintln!("Error: {}", e);
    }
}
```

## Performance

Performance characteristics (typical on modern hardware):

- **Exact match**: < 1ms for files up to 1MB
- **Single fuzzy block**: < 50ms for average files
- **Multiple blocks**: Linear in number of blocks
- **Levenshtein matching**: O(n*m) where n=content, m=search length

For best performance:
1. Use exact matches when possible
2. Keep search blocks reasonably sized
3. Avoid very long search strings in fuzzy mode
4. Consider pre-validating content format

## Integration with TurboEdit Tools

This crate is part of the TurboEdit ecosystem:

- **turboedit-core**: Edit engine + error types (this crate)
- **turboedit-tools**: File I/O operations + edit integration
- **turboedit-server**: MCP server for LLM integration

See [turboedit-tools](../turboedit-tools) for complete file operations with built-in edit support.

## Testing

Run the comprehensive test suite:

```bash
cargo test --lib
```

Tests include:
- Parse block validation
- All matching strategies
- Unicode handling
- Hash consistency
- Dry-run mode
- Edge cases (empty content, very long strings, etc.)

## Inspired By

TurboEdit Core is inspired by proven patterns from [aider](https://github.com/paul-gauthier/aider), which demonstrated a **3X reduction in GPT-4 laziness** through strategic use of git merge conflict format for edits.

## License

MIT

## Contributing

Contributions welcome! Please ensure:
- All tests pass
- New features include test coverage
- Documentation is updated
- Code follows Rust conventions

## Related Resources

- [aider on GitHub](https://github.com/paul-gauthier/aider)
- [TurboMCP](https://github.com/epistates/turbomcp)
- [TurboEdit Repository](https://github.com/epistates/turboedit)
