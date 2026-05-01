# TurboEdit Architecture - Industry Best Practices

## Overview

TurboEdit is an LLM-optimized file editing MCP server built with **best-in-class Rust libraries**. This document outlines the architecture using industry-standard libraries for text editing, diff/patch, conflict resolution, semantic analysis, and persistent change tracking with rollback support.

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

### 3. Semantic Code Analysis (NEW in v0.3.0)

#### **tree-sitter** - AST-Based Analysis
- **Purpose**: Incremental parsing and semantic code understanding
- **Why**: Used by GitHub and most modern IDEs for precise symbol extraction
- **Usage**: Function, class, and method identification via `semantic_search`
- **Crates**: `tree-sitter = "0.25"`, `tree-sitter-rust`, `tree-sitter-python`, etc.

### 4. Diff & Patch Operations

#### **similar** - Diff Generation
- **Purpose**: Generate unified diffs for previews
- **Why**: Industry standard, high-quality output
- **Usage**: Dry-run previews, change visualization
- **Crate**: `similar = "2"`

#### **dissimilar** - Google's diff-match-patch Algorithm
- **Purpose**: High-quality diff/patch operations
- **Why**: Google's proven algorithm, used in production by many tools
- **Usage**: Apply patches, reverse patches for rollback
- **Crate**: `dissimilar = "1"`

### 5. Git Integration (Modernized in v0.3.0)

#### **gix** - Native Git Integration
- **Purpose**: High-performance repository status and navigation
- **Why**: Pure Rust `gitoxide` implementation, faster than shelling out
- **Usage**: Precise `git_status` reporting and `.gitignore`-aware directory walking
- **Crate**: `gix = "0.68"` (with `status` and `dirwalk` features)

### 6. MCP Protocol & Server Stack

#### **TurboMCP v3** - SOTA MCP Implementation
- **Purpose**: High-performance Model Context Protocol infrastructure
- **Why**: Native Rust, SIMD JSON parsing, advanced transport support
- **Usage**: Server lifecycle, tool registration, and communication
- **Crate**: `turbomcp = "3.0.7"`

### 7. Persistent Snapshot Storage

#### **rusqlite** - SQLite Storage
- **Purpose**: Persistent snapshot storage that survives restarts
- **Why**: Single-file database, ACID compliant, WAL mode support
- **Usage**: Store file snapshots and workspace snapshots
- **Crate**: `rusqlite = "0.32"`

### 8. Content Hashing

#### **blake3** - Fast Cryptographic Hashing
- **Purpose**: Content-addressable hashing for conflict detection
- **Why**: Faster than SHA-256, cryptographically secure
- **Usage**: Hash file contents for change detection and deduplication
- **Crate**: `blake3 = "1"`

---

## New Architecture

### Core Components

```
┌─────────────────────────────────────────────────────────────┐
│                     EditEngine (Refactored)                  │
├─────────────────────────────────────────────────────────────┤
│  Uses: ropey, stringzilla, tree-sitter, dissimilar, imbl    │
└─────────────────────────────────────────────────────────────┘
                           │
        ┌──────────────────┼──────────────────┐
        │                  │                  │
┌───────▼────────┐ ┌──────▼──────┐ ┌────────▼────────┐
│ SearchEngine   │ │ PatchEngine │ │ HistoryManager  │
├────────────────┤ ├─────────────┤ ├─────────────────┤
│ - tree-sitter  │ │ - dissimilar│ │ - SQLite (WAL)  │
│ - stringzilla  │ │ - similar   │ │ - blake3        │
│ - regex        │ │ - diffy     │ │ - ropey         │
└────────────────┘ └─────────────┘ └─────────────────┘
```

---

## Key Improvements in v0.3.0

### 1. Semantic Navigation
Tree-sitter integration enables LLMs to "see" code structure without reading the whole file. `semantic_search` provides a structured list of functions, classes, and structs with precise line ranges.

### 2. O(N) Git Status
The new `gix`-powered status engine avoids expensive recursion where possible, correctly leveraging the Git index for instant performance even in large repositories.

### 3. TurboMCP v3 Stack
Migrated to the latest protocol version, enabling:
- SIMD-accelerated JSON-RPC parsing
- Native OpenTelemetry telemetry
- Non-blocking Network Transports (HTTP/WebSocket)

---

## Implementation Status

### Phase 1: Core Modernization ✅ COMPLETE
- [x] Migrate to **TurboMCP v3**
- [x] Integrate **turbomcp-telemetry** for structured logging
- [x] Update dependencies to latest 2026 SOTA versions

### Phase 2: Semantic Engine ✅ COMPLETE
- [x] Integrate **Tree-sitter** for core languages
- [x] Implement `semantic_search` tool
- [x] Optimize AST traversal with `StreamingIterator`

### Phase 3: High-Performance VCS ✅ COMPLETE
- [x] Replace manual directory walking with native **`gix`** status
- [x] Correctly handle staged/unstaged changes
- [x] Implement `.gitignore`-aware `list_files_recursive`

---

## Benefits

1. **Industry Standard**: Using proven libraries from production systems
2. **SOTA Performance**: SIMD search, incremental parsing, native VCS
3. **Observability**: Built-in OpenTelemetry metrics and structured logging
4. **Reliability**: ACID-compliant snapshot storage with WAL mode
5. **Google Grade**: Comprehensive error handling, security-first path resolution
