# TurboEdit Architecture - Industry Best Practices

## Overview

TurboEdit is an LLM-optimized file editing MCP server built with **best-in-class Rust libraries**. This document outlines the architecture using industry-standard libraries for text editing, diff/patch, conflict resolution, and persistent change tracking with rollback support.

## Core Principle

**We do NOT roll our own implementations.** Every component uses battle-tested, production-ready Rust libraries.

---

## Library Stack

### 1. Text Representation & Manipulation

#### **ropey** - Rope Data Structure
- **Purpose**: Efficient text buffer representation for large files
- **Why**: Used by Helix editor, handles large files with O(log n) operations
- **Usage**: Internal text buffer for efficient edits
- **Crate**: `ropey = "1"`

```rust
use ropey::Rope;

// Fast insertion, deletion, slicing on large text
let rope = Rope::from_str(content);
rope.insert(pos, "new text");
```

### 2. Search & Pattern Matching

#### **regex** - Regular Expression Engine
- **Purpose**: Complex pattern matching
- **Why**: Industry standard, guaranteed linear time
- **Usage**: Search operations, pattern validation
- **Crate**: `regex = "1"`

#### **stringzilla** - SIMD-Accelerated String Search
- **Purpose**: Ultra-fast string search for finding multiple occurrences
- **Why**: SIMD acceleration, much faster than std `find()`
- **Usage**: Detect ambiguous matches (multiple occurrences)
- **Crate**: `stringzilla = "3"`

```rust
use stringzilla::sz;

// Find ALL occurrences to detect ambiguity
let matches = sz(content).find_all(search_text);
if matches.count() > 1 {
    return Err(Error::AmbiguousMatch { count: matches.count() });
}
```

### 3. Diff & Patch Operations

#### **similar** (KEEP) - Diff Generation
- **Purpose**: Generate unified diffs for previews
- **Why**: Already in use, industry standard, works well
- **Usage**: Dry-run previews, change visualization
- **Crate**: `similar = "2"` ✅ Already using

#### **dissimilar** - Google's diff-match-patch Algorithm
- **Purpose**: High-quality diff/patch operations
- **Why**: Google's proven algorithm, used in production by many tools
- **Usage**: Apply patches, reverse patches for rollback
- **Crate**: `dissimilar = "1"`

```rust
use dissimilar::{diff, patch};

// Create patch from diff
let chunks = diff(old, new);
// Apply patch (can be reversed for rollback)
let result = patch(old, &chunks);
```

#### **imara-diff** - High-Performance Myers Diff
- **Purpose**: Faster diff algorithm for large files
- **Why**: Optimized Myers algorithm, better than `similar` for large files
- **Usage**: Alternative to `similar` if performance critical
- **Crate**: `imara-diff = "0.1"` (optional, evaluate vs `similar`)

### 4. Fuzzy Matching

#### **strsim** - String Similarity
- **Purpose**: Fuzzy string matching for resilient edits
- **Why**: Multiple algorithms (Levenshtein, Jaro-Winkler), battle-tested
- **Usage**: Find matches even when LLM output has minor differences
- **Crate**: `strsim = "0.11"`

```rust
use strsim::levenshtein;

// Calculate edit distance for fuzzy matching
let distance = levenshtein(search_text, content_segment);
let similarity = 1.0 - (distance as f64 / max_len as f64);
if similarity > 0.8 { /* close enough match */ }
```

### 5. Conflict Resolution & 3-Way Merge

#### **similar** - TextDiff-based 3-Way Merge
- **Purpose**: Automatic conflict resolution for concurrent edits
- **Why**: Line-by-line diff with ChangeTag for clean merge logic
- **Usage**: Merge base, ours, and theirs with conflict detection
- **Crate**: `similar = "2"` (already used for diff)

```rust
use similar::{TextDiff, ChangeTag};

// 3-way merge using TextDiff
let ours_diff = TextDiff::from_lines(base, ours);
let theirs_diff = TextDiff::from_lines(base, theirs);
// Compare changes and merge, marking conflicts where both sides modified
```

### 6. Persistent Snapshot Storage

#### **rusqlite** - SQLite Storage
- **Purpose**: Persistent snapshot storage that survives restarts
- **Why**: Single-file database, ACID compliant, no external dependencies
- **Usage**: Store file snapshots and workspace snapshots
- **Crate**: `rusqlite = "0.32"` (with bundled feature)

```rust
use rusqlite::{Connection, params};

// Store snapshots in SQLite database
let conn = Connection::open(".turboedit/snapshots.db")?;
conn.execute(
    "INSERT INTO snapshots (file_path, hash, content, timestamp) VALUES (?1, ?2, ?3, ?4)",
    params![path, hash, content, timestamp],
)?;
```

### 7. Git Integration

#### **gix** - Native Git Integration
- **Purpose**: Read git repository status without shelling out
- **Why**: Pure Rust, fast, direct access to index and worktree
- **Usage**: Detect modified, added, deleted, and untracked files
- **Crate**: `gix = "0.68"`

```rust
use gix::discover;

// Discover repository and get status
let repo = gix::discover(&working_dir)?;
let index = repo.index()?;
// Compare worktree to index for status
```

### 8. Unified Diff Parsing

#### **diffy** - Unified Diff Parsing
- **Purpose**: Parse and apply unified diff patches
- **Why**: Standard diff format support, clean API
- **Usage**: Parse patches from `git diff` or generate patches
- **Crate**: `diffy = "0.4"`

```rust
use diffy::{create_patch, apply};

// Create a unified diff patch
let patch = create_patch(old_content, new_content);
// Apply patch to content
let result = apply(old_content, &patch)?;
```

### 9. Content Hashing

#### **blake3** - Fast Cryptographic Hashing
- **Purpose**: Content-addressable hashing for conflict detection
- **Why**: Faster than SHA-256, cryptographically secure
- **Usage**: Hash file contents for change detection and deduplication
- **Crate**: `blake3 = "1"`

```rust
use blake3;

// Hash content for conflict detection
let hash = blake3::hash(content.as_bytes());
let hash_hex = hash.to_hex().to_string();
```

---

## New Architecture

### Core Components

```
┌─────────────────────────────────────────────────────────────┐
│                     EditEngine (Refactored)                  │
├─────────────────────────────────────────────────────────────┤
│  Uses: ropey, stringzilla, regex, dissimilar, imbl          │
└─────────────────────────────────────────────────────────────┘
                           │
        ┌──────────────────┼──────────────────┐
        │                  │                  │
┌───────▼────────┐ ┌──────▼──────┐ ┌────────▼────────┐
│ SearchEngine   │ │ PatchEngine │ │ HistoryManager  │
├────────────────┤ ├─────────────┤ ├─────────────────┤
│ - stringzilla  │ │ - dissimilar│ │ - imbl::Vector  │
│ - regex        │ │ - similar   │ │ - gix-object    │
│ - ropey        │ │ - ropey     │ │ - ropey         │
└────────────────┘ └─────────────┘ └─────────────────┘
```

### Search & Replace Flow (New)

1. **Parse SEARCH/REPLACE blocks** (existing parser - works well)
2. **Create Rope from content** (`ropey::Rope`)
3. **For each block**:
   - Use `stringzilla` to find ALL occurrences
   - **FAIL if > 1 match** (aider behavior - require uniqueness)
   - Use `ropey` operations for the edit
   - Generate patch with `dissimilar`
4. **Create transaction** (`imbl` snapshot)
5. **Apply edits** to Rope
6. **Validate** no conflicts
7. **Commit or rollback** transaction

### Rollback System (NEW FEATURE)

```rust
pub struct HistoryManager {
    /// History stored as snapshots (imbl Vector for efficiency)
    history: Vector<Snapshot>,
    /// Custom storage location (NOT .git)
    storage_dir: PathBuf, // e.g., .turboedit/
}

pub struct Snapshot {
    /// Content hash using gix-hash
    hash: gix_hash::ObjectId,
    /// Timestamp
    timestamp: SystemTime,
    /// Optional message
    message: Option<String>,
    /// Rope snapshot (structural sharing via imbl)
    content: Rope,
}

impl HistoryManager {
    pub fn snapshot(&mut self, rope: &Rope, message: Option<String>) -> ObjectId {
        // Create snapshot using imbl (cheap)
        // Hash content using gix-hash
        // Store in .turboedit/ directory
    }
    
    pub fn rollback_to(&self, hash: &ObjectId) -> Result<Rope> {
        // Find snapshot by hash
        // Return the Rope from that snapshot
    }
    
    pub fn list_history(&self) -> Vec<SnapshotInfo> {
        // List all snapshots
    }
}
```

**Storage Location**: `.turboedit/` in the working directory
- **Not** `.git` - no interference with actual git repos
- Content-addressable storage like git
- Uses `gix-object` for the model, NOT a full git repository

---

## Key Improvements

### 1. Ambiguity Detection (NEW)
```rust
use stringzilla::sz;

fn find_unique_match(&self, content: &str, search: &str) -> Result<usize> {
    let all_matches: Vec<_> = sz(content)
        .find_all(search)
        .collect();
    
    match all_matches.len() {
        0 => Err(Error::NotFound),
        1 => Ok(all_matches[0]),
        n => Err(Error::AmbiguousMatch { 
            count: n,
            positions: all_matches,
            help: "Search text appears multiple times. Provide more context."
        }),
    }
}
```

### 2. No Custom Fuzzy Matching
- **Remove** custom Levenshtein implementation
- **Remove** custom whitespace/indentation matching
- **Keep only**: Exact match with `stringzilla`
- **Reason**: Custom fuzzy matching is error-prone. LLMs should provide exact text or enough context.

**If fuzzy needed later**: Use `textdistance` crate (many algorithms)

### 3. Transaction-Based Editing
```rust
pub fn apply_edits_transactional(
    &self,
    content: &str,
    blocks: &[SearchReplaceBlock],
) -> Result<EditResult> {
    // Create transaction with imbl snapshot
    let mut tx = EditTransaction::new(content);
    
    for block in blocks {
        tx.apply_edit(block)?; // Can fail without affecting state
    }
    
    // Only commit if all succeed
    tx.commit()
}
```

### 4. Rollback Support
```rust
pub fn edit_file_with_history(
    &mut self,
    path: &Path,
    blocks: &[SearchReplaceBlock],
    message: Option<String>,
) -> Result<EditResult> {
    let content = fs::read_to_string(path)?;
    
    // Snapshot BEFORE edit
    self.history.snapshot(&content, Some("before edit".into()));
    
    // Apply edits
    let result = self.apply_edits(&content, blocks)?;
    
    // Snapshot AFTER edit
    self.history.snapshot(&result.new_content, message);
    
    // Write to file
    fs::write(path, &result.new_content)?;
    
    Ok(result)
}

pub fn rollback_file(&self, path: &Path, hash: &ObjectId) -> Result<()> {
    let rope = self.history.rollback_to(hash)?;
    fs::write(path, rope.to_string())?;
    Ok(())
}
```

---

## Implementation Status

### Phase 1: Core Dependencies ✅ COMPLETE
- [x] Add `ropey`, `stringzilla` for text representation and SIMD search
- [x] Add `similar` for diff generation and 3-way merge
- [x] Add `strsim` for fuzzy string matching
- [x] Add `diffy` for unified diff parsing
- [x] Add `rusqlite` for persistent snapshot storage
- [x] Add `gix` for git integration
- [x] Add `blake3` for fast content hashing

### Phase 2: Refactor Edit Engine ✅ COMPLETE
- [x] Replace String with `Rope` for text representation
- [x] Implement ambiguity detection with `stringzilla`
- [x] Implement fuzzy matching with `strsim` (indentation-aware, whitespace-tolerant)
- [x] Implement 3-way merge with `similar` TextDiff
- [x] Implement unified diff parsing with `diffy`

### Phase 3: Add History System ✅ COMPLETE
- [x] Implement `SnapshotStore` with SQLite for persistence
- [x] Add `.turboedit/snapshots.db` storage
- [x] Implement snapshot, rollback, list_snapshots operations
- [x] Implement workspace-wide snapshots and restore
- [x] Implement git_status with `gix`

### Phase 4: Server Integration ✅ COMPLETE
- [x] Update MCP tools to use new FileTools API
- [x] Add ProtocolResult type for MCP compatibility
- [x] Update StandardResponse pattern for LLM output
- [x] Export all types from turboedit-tools

---

## Benefits

1. **Industry Standard**: Using proven libraries from production systems
2. **No Custom Code**: Every component is battle-tested
3. **Better Performance**: SIMD acceleration, efficient data structures
4. **Rollback Support**: Time-travel editing without .git conflicts
5. **Clear Errors**: Ambiguous matches fail with helpful messages
6. **Maintainable**: Less custom code = less maintenance burden

---

## References

- **ropey**: https://docs.rs/ropey (Used by Helix editor)
- **stringzilla**: https://docs.rs/stringzilla (SIMD string operations)
- **dissimilar**: https://docs.rs/dissimilar (Google's diff-match-patch)
- **similar**: https://docs.rs/similar (Current diff library)
- **reconcile-text**: https://docs.rs/reconcile-text (3-way merge)
- **imbl**: https://docs.rs/imbl (Persistent data structures)
- **gix-object**: https://docs.rs/gix-object (Git object model)
- **regex**: https://docs.rs/regex (Standard regex)

