# turboedit-core

**Byte-accurate, ambiguity-aware SEARCH/REPLACE editing for LLM workflows.**

TurboEdit Core is the editing engine used by `turboedit-tools` and
`turboedit-server`. It applies targeted edits instead of rewriting complete
files and exposes typed results for parsing, matching, hashing, diffs, and
reconciliation.

## Features

- Git-merge-style SEARCH/REPLACE blocks.
- Four matching strategies: exact, indentation-normalized,
  whitespace-normalized, and fuzzy.
- Ambiguity errors instead of silently selecting between tied matches.
- Byte-accurate Unicode and CRLF handling.
- SHA-256 content hashes over NFC-normalized text.
- Dry-run unified diff previews through `diffy`.
- Conflict-free line reconciliation through `reconcile-text`.
- In-memory snapshot history with `imbl` and `ropey`.

## Installation

```toml
[dependencies]
turboedit-core = "0.5"
```

## Basic Usage

```rust
use turboedit_core::EditEngine;

fn main() -> turboedit_core::Result<()> {
    let engine = EditEngine::new();
    let content = "Hello world";
    let edits = concat!(
        "<<<<<<< SEARCH\n",
        "Hello world\n",
        "=======\n",
        "Hello universe\n",
        ">>>>>>> REPLACE",
    );

    let blocks = engine.parse_blocks(edits)?;
    let (modified_content, warnings, strategies) =
        engine.apply_blocks(content, &blocks)?;

    assert_eq!(modified_content, "Hello universe");
    assert!(warnings.is_empty());
    assert_eq!(strategies.len(), 1);
    Ok(())
}
```

## Metadata And Persistence

`apply_edits` returns hashes, warnings, strategy information, and an optional
dry-run diff. Use `apply_edits_with_content` when the caller must persist the
exact content that was validated.

```rust
use turboedit_core::EditEngine;

fn main() -> turboedit_core::Result<()> {
    let engine = EditEngine::new();
    let content = "Original";
    let edits = concat!(
        "<<<<<<< SEARCH\n",
        "Original\n",
        "=======\n",
        "Updated\n",
        ">>>>>>> REPLACE",
    );
    let blocks = engine.parse_blocks(edits)?;
    let (result, new_content) =
        engine.apply_edits_with_content(content, &blocks, false)?;

    assert!(result.success);
    assert_eq!(turboedit_core::compute_hash(&new_content), result.new_hash);
    Ok(())
}
```

A dry run generates a preview without returning new content to persist:

```rust
use turboedit_core::EditEngine;

fn main() -> turboedit_core::Result<()> {
    let engine = EditEngine::new();
    let content = "Original";
    let edits = concat!(
        "<<<<<<< SEARCH\n",
        "Original\n",
        "=======\n",
        "Updated\n",
        ">>>>>>> REPLACE",
    );
    let blocks = engine.parse_blocks(edits)?;
    let result = engine.apply_edits(content, &blocks, true)?;
    if let Some(diff) = result.diff_preview {
        println!("{diff}");
    }
    Ok(())
}
```

## Matching Behavior

The fallback order is:

1. Exact byte match.
2. Indentation-normalized match (re-indents replacement lines by the matched
   leading-whitespace delta while preserving relative indentation).
3. Whitespace-normalized match.
4. Fuzzy Levenshtein match above the configured similarity threshold,
   accelerated by an exact character-frequency lower bound.

Fallback matches record warnings. If more than one location is equally valid,
the operation returns `Error::AmbiguousMatch` unless `allow_ambiguous` was
explicitly enabled. Search positions are byte offsets, and the engine checks
that every match and replacement boundary is valid UTF-8. Exact matching also
detects overlapping occurrences, while fuzzy matching evaluates every
same-line-count candidate without a lossy prefix prefilter.

## Configuration

```rust
use turboedit_core::{EditConfig, EditEngine};

let config = EditConfig {
    allow_ambiguous: false,
    enable_fuzzy_matching: true,
    max_levenshtein_distance: 5,
    min_similarity_ratio: 0.85,
    normalize_indentation: true,
    normalize_whitespace: true,
};

let engine = EditEngine::with_config(config);
```

For exact-only matching, use `EditConfig::exact_only()` (all fallbacks and
`allow_ambiguous` disabled). `MatchStrategy::is_exact()` checks whether a
reported strategy was an exact match. Use `diff_stats(old, new)` to compute
`DiffStats { lines_added, lines_removed, hunks }`.

## SEARCH/REPLACE Format

```text
    <<<<<<< SEARCH
    text to find
    =======
    replacement text
    >>>>>>> REPLACE
```

Multiple blocks are applied sequentially, so later blocks see earlier edits.
Include enough surrounding context to make each search unique.

The parser accepts JSON wrappers such as an object with an `edits` string.
It also tolerates variations in marker width and escaped newlines in
single-line payloads. Prefer plain blocks when generating edits directly.

## Insert lines

When the insertion point is known, `insert_at_line` inserts before a
one-based line number. Use the line count plus one to append. The engine
adapts the insertion to the existing line endings.

```rust
use turboedit_core::EditEngine;

fn main() -> turboedit_core::Result<()> {
    let engine = EditEngine::new();
    let updated = engine.insert_at_line("first\r\nlast\r\n", 2, "middle")?;
    assert_eq!(updated, "first\r\nmiddle\r\nlast\r\n");
    Ok(())
}
```

## Hashing

```rust
use turboedit_core::compute_hash;

let original = compute_hash("café");
let decomposed = compute_hash("cafe\u{0301}");
assert_eq!(original, decomposed);
```

Hashes are SHA-256 digests of NFC-normalized UTF-8. They are suitable for
optimistic concurrency checks and content addressing, not for authentication
or password storage.

## Reconciliation

`three_way_merge(base, ours, theirs)` uses `reconcile-text` line tokenization
and preserves both sides' edits without conflict markers. The compatibility
fields `conflicts` and `conflict_regions` are therefore always zero/empty
after successful reconciliation. This does not prove semantic compatibility;
callers should review the merged text and run tests.

## Errors

The main error type includes these variants.

- `ParseError { reason }`
- `SearchNotFound(String)`
- `AmbiguousMatch { count, positions }`
- `HashMismatch { expected, actual }`
- `PathTraversal(PathBuf)`
- `FileNotFound(PathBuf)`
- `SnapshotNotFound(String)`
- `InvalidInput { message }`
- `Io(std::io::Error)`
- `Other(String)`
- `External(...)` for protocol-layer control flow

Match failures retain their typed variants so MCP and CLI callers can give
the model actionable correction guidance. `Error::code(&self)` returns a
stable machine-readable string (such as `"HASH_MISMATCH"` or
`"AMBIGUOUS_MATCH"`), and `Error::is_client_error(&self)` distinguishes
caller-fixable errors from I/O and internal failures.

## Testing

```bash
cargo test -p turboedit-core
```

The suite covers parsing, exact and fallback matching, ambiguity rejection,
Unicode boundaries, CRLF offsets, dry-run diffs, snapshots, and
reconciliation.

## License

Copyright (c) 2026 Epistates, Inc. Licensed under MIT or Apache-2.0, at your option.
