//! LLM-optimized edit engine using best-in-class Rust libraries
//!
//! This implementation uses:
//! - `ropey` for efficient text representation
//! - `stringzilla` for SIMD-accelerated string search
//! - `strsim` for fuzzy matching (Levenshtein distance)
//! - `diffy` for proper unified diff parsing and patching
//! - `reconcile-text` for conflict-free 3-way text reconciliation
//! - `imbl` for efficient snapshots and rollback
//!
//! Key features:
//! - SIMD-accelerated exact search for maximum performance
//! - Intelligent fuzzy matching with indentation normalization
//! - Whitespace-tolerant matching as fallback
//! - Levenshtein distance for near-match suggestions
//! - Three-way text reconciliation with a semantic-review caveat
//! - Transaction-based editing with rollback support
//! - Uses industry-standard libraries throughout

use crate::{Error, Result};
use imbl::Vector;
use ropey::Rope;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::SystemTime;
use unicode_normalization::UnicodeNormalization;

/// Canonical example of the edit format. Kept next to the parser so tool
/// descriptions and error messages can teach the exact syntax.
pub const SEARCH_REPLACE_FORMAT_EXAMPLE: &str =
    "<<<<<<< SEARCH\nold text\n=======\nnew text\n>>>>>>> REPLACE";

/// A single SEARCH/REPLACE block
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchReplaceBlock {
    /// Text to search for (must match exactly and uniquely)
    pub search: String,
    /// Replacement text
    pub replace: String,
}

/// Match strategy used for finding text
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum MatchStrategy {
    /// Exact match found
    Exact,
    /// Match found after normalizing indentation
    IndentationNormalized,
    /// Match found after normalizing whitespace
    WhitespaceNormalized,
    /// Fuzzy match with Levenshtein distance
    Fuzzy { distance: usize, similarity: f64 },
}

impl MatchStrategy {
    /// Returns `true` if the match was found via exact matching.
    pub fn is_exact(&self) -> bool {
        matches!(self, Self::Exact)
    }
}

/// Summary statistics for a unified diff between two texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStats {
    /// Number of added lines (excluding diff headers).
    pub lines_added: usize,
    /// Number of removed lines (excluding diff headers).
    pub lines_removed: usize,
    /// Number of diff hunks.
    pub hunks: usize,
}

/// Compute line-addition, line-removal, and hunk counts from `old` to `new`.
pub fn diff_stats(old: &str, new: &str) -> DiffStats {
    let patch = diffy::create_patch(old, new);
    let mut lines_added = 0;
    let mut lines_removed = 0;
    let hunks = patch.hunks().len();
    for hunk in patch.hunks() {
        for line in hunk.lines() {
            match line {
                diffy::Line::Insert(_) => lines_added += 1,
                diffy::Line::Delete(_) => lines_removed += 1,
                diffy::Line::Context(_) => {}
            }
        }
    }
    DiffStats {
        lines_added,
        lines_removed,
        hunks,
    }
}

/// Result of a search operation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    /// Byte position in the original content
    pub position: usize,
    /// Strategy used to find the match
    pub strategy: MatchStrategy,
    /// The actual matched text (may differ from search if fuzzy)
    pub matched_text: String,
}

/// Result of applying edits
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditResult {
    /// Whether edits were applied successfully
    pub success: bool,
    /// Old content hash (SHA-256)
    pub old_hash: String,
    /// New content hash (SHA-256)
    pub new_hash: String,
    /// Number of blocks successfully applied
    pub blocks_applied: usize,
    /// Total blocks attempted
    pub total_blocks: usize,
    /// Preview of changes (if dry_run)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_preview: Option<String>,
    /// Warning messages
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Match strategies used for each block
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_strategies: Vec<MatchStrategy>,
}

/// Result of a 3-way merge operation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeResult {
    /// Whether reconciliation completed successfully.
    pub success: bool,
    /// Merged content
    pub merged_content: String,
    /// Compatibility field; conflict-free reconciliation reports zero.
    pub conflicts: usize,
    /// Compatibility field; conflict-free reconciliation leaves this empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_regions: Vec<ConflictRegion>,
    /// Base version hash
    pub base_hash: String,
    /// New merged hash
    pub new_hash: String,
}

/// A conflict region from 3-way merge
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictRegion {
    /// Line number where conflict starts
    pub start_line: usize,
    /// Line number where conflict ends
    pub end_line: usize,
    /// Our version of the conflicting text
    pub ours: String,
    /// Their version of the conflicting text
    pub theirs: String,
}

/// Configuration for edit engine
#[derive(Debug, Clone)]
pub struct EditConfig {
    /// Whether to allow multiple matches (default: false - aider behavior)
    pub allow_ambiguous: bool,
    /// Enable fuzzy matching as fallback (default: true)
    pub enable_fuzzy_matching: bool,
    /// Maximum Levenshtein distance for fuzzy matching (default: 5)
    pub max_levenshtein_distance: usize,
    /// Minimum similarity ratio for fuzzy matching (default: 0.85)
    pub min_similarity_ratio: f64,
    /// Enable indentation normalization (default: true)
    pub normalize_indentation: bool,
    /// Enable whitespace normalization (default: true)
    pub normalize_whitespace: bool,
}

impl Default for EditConfig {
    fn default() -> Self {
        Self {
            allow_ambiguous: false,
            enable_fuzzy_matching: true,
            max_levenshtein_distance: 5,
            min_similarity_ratio: 0.85,
            normalize_indentation: true,
            normalize_whitespace: true,
        }
    }
}

impl EditConfig {
    /// Configuration that permits only unique exact matches (all fallbacks disabled).
    pub fn exact_only() -> Self {
        Self {
            allow_ambiguous: false,
            enable_fuzzy_matching: false,
            max_levenshtein_distance: 0,
            min_similarity_ratio: 1.0,
            normalize_indentation: false,
            normalize_whitespace: false,
        }
    }
}

/// Modern edit engine using best-in-class libraries
#[derive(Clone)]
pub struct EditEngine {
    config: EditConfig,
}

#[derive(Debug, Clone, Copy)]
struct LineSpan {
    start: usize,
    /// End of the line content, excluding its `\n` or `\r\n` terminator.
    content_end: usize,
}

/// Byte spans matching `str::lines()` semantics, including CRLF handling.
fn line_spans(text: &str) -> Vec<LineSpan> {
    if text.is_empty() {
        return Vec::new();
    }

    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut start = 0;

    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'\n' {
            continue;
        }
        let content_end = if index > start && bytes[index - 1] == b'\r' {
            index - 1
        } else {
            index
        };
        spans.push(LineSpan { start, content_end });
        start = index + 1;
    }

    if start < text.len() {
        spans.push(LineSpan {
            start,
            content_end: text.len(),
        });
    }

    spans
}

fn span_text<'a>(text: &'a str, span: &LineSpan) -> &'a str {
    &text[span.start..span.content_end]
}

fn line_window(
    text: &str,
    spans: &[LineSpan],
    start_line: usize,
    line_count: usize,
) -> (String, String, usize) {
    let window_spans = &spans[start_line..start_line + line_count];
    let comparison = window_spans
        .iter()
        .map(|span| span_text(text, span))
        .collect::<Vec<_>>()
        .join("\n");
    let matched = text[window_spans[0].start..window_spans[line_count - 1].content_end].to_string();
    (comparison, matched, window_spans[0].start)
}

fn char_prefix(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineEndingStyle {
    Crlf,
    Lf,
    Unchanged,
}

fn dominant_line_ending(reference: &str) -> LineEndingStyle {
    let crlf = reference.matches("\r\n").count();
    let lf = reference.matches('\n').count().saturating_sub(crlf);

    if crlf > lf {
        LineEndingStyle::Crlf
    } else if lf > 0 {
        LineEndingStyle::Lf
    } else {
        LineEndingStyle::Unchanged
    }
}

fn apply_line_ending(text: &str, style: LineEndingStyle) -> String {
    match style {
        LineEndingStyle::Crlf => text.replace("\r\n", "\n").replace('\n', "\r\n"),
        LineEndingStyle::Lf => text.replace("\r\n", "\n"),
        LineEndingStyle::Unchanged => text.to_string(),
    }
}

fn leading_whitespace(line: &str) -> &str {
    let end = line
        .char_indices()
        .find(|(_, ch)| !ch.is_whitespace())
        .map(|(idx, _)| idx)
        .unwrap_or(line.len());
    &line[..end]
}

fn first_non_empty_indent(text: &str) -> &str {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .map(leading_whitespace)
        .unwrap_or("")
}

fn split_line_and_ending(segment: &str) -> (&str, &str) {
    if let Some(body) = segment.strip_suffix("\r\n") {
        (body, "\r\n")
    } else if let Some(body) = segment.strip_suffix('\n') {
        (body, "\n")
    } else {
        (segment, "")
    }
}

fn common_leading_prefix<'a>(text: &str, candidate: &'a str) -> &'a str {
    let mut common_len = candidate.len();
    let mut saw_line = false;

    for segment in text.split_inclusive('\n') {
        let (body, _) = split_line_and_ending(segment);
        if body.trim().is_empty() {
            continue;
        }
        saw_line = true;
        let ws = leading_whitespace(body);
        let shared = candidate
            .bytes()
            .zip(ws.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        // Ensure we stay on a UTF-8 char boundary.
        let mut boundary = shared.min(common_len);
        while !candidate.is_char_boundary(boundary) {
            boundary -= 1;
        }
        common_len = boundary;
        if common_len == 0 {
            break;
        }
    }

    if saw_line {
        &candidate[..common_len]
    } else {
        ""
    }
}

/// Adjust every non-empty line in `replace` by the indentation delta between
/// the first non-empty line of `matched` and `search`, preserving relative
/// indentation and leaving zero-delta matches untouched.
fn reindent_replacement(replace: &str, matched: &str, search: &str) -> String {
    let matched_indent = first_non_empty_indent(matched);
    let search_indent = first_non_empty_indent(search);

    if matched_indent == search_indent {
        return replace.to_string();
    }

    let (strip_prefix, add_prefix) = if let Some(extra) = matched_indent.strip_prefix(search_indent)
    {
        ("", extra)
    } else if let Some(remove) = search_indent.strip_prefix(matched_indent) {
        (common_leading_prefix(replace, remove), "")
    } else {
        (
            common_leading_prefix(replace, search_indent),
            matched_indent,
        )
    };

    let mut out = String::with_capacity(replace.len() + add_prefix.len() * 4);
    for segment in replace.split_inclusive('\n') {
        let (body, ending) = split_line_and_ending(segment);
        if body.trim().is_empty() {
            out.push_str(body);
        } else {
            let trimmed = body.strip_prefix(strip_prefix).unwrap_or(body);
            out.push_str(add_prefix);
            out.push_str(trimmed);
        }
        out.push_str(ending);
    }
    out
}

/// Precomputed character frequency histogram for exact Levenshtein lower-bound
/// pruning: `levenshtein(a, b) >= ceil(sum_c |f_a(c) - f_b(c)| / 2)`.
struct CharHistogram {
    ascii: [i32; 128],
    non_ascii: HashMap<char, i32>,
    is_ascii: bool,
}

impl CharHistogram {
    fn from_str(text: &str) -> Self {
        let mut ascii = [0i32; 128];
        let mut non_ascii = HashMap::new();
        let mut is_ascii = true;

        for ch in text.chars() {
            if ch.is_ascii() {
                ascii[ch as usize] += 1;
            } else {
                is_ascii = false;
                *non_ascii.entry(ch).or_insert(0) += 1;
            }
        }

        Self {
            ascii,
            non_ascii,
            is_ascii,
        }
    }

    /// Lower bound on Levenshtein distance between the indexed string and the
    /// `\n`-joined lines in `lines`.
    fn levenshtein_lower_bound(&self, lines: &[&str]) -> usize {
        let newline_count = lines.len().saturating_sub(1);
        let window_is_ascii = self.is_ascii && lines.iter().all(|line| line.is_ascii());

        if window_is_ascii {
            let mut diff = self.ascii;
            diff[b'\n' as usize] -= newline_count as i32;
            for line in lines {
                for &byte in line.as_bytes() {
                    diff[byte as usize] -= 1;
                }
            }
            let total: usize = diff.iter().map(|d| d.unsigned_abs() as usize).sum();
            return total.div_ceil(2);
        }

        let mut ascii_diff = self.ascii;
        let mut non_ascii_diff = self.non_ascii.clone();
        ascii_diff[b'\n' as usize] -= newline_count as i32;
        for line in lines {
            for ch in line.chars() {
                if ch.is_ascii() {
                    ascii_diff[ch as usize] -= 1;
                } else {
                    *non_ascii_diff.entry(ch).or_insert(0) -= 1;
                }
            }
        }
        let ascii_total: usize = ascii_diff.iter().map(|d| d.unsigned_abs() as usize).sum();
        let non_ascii_total: usize = non_ascii_diff
            .values()
            .map(|d| d.unsigned_abs() as usize)
            .sum();
        (ascii_total + non_ascii_total).div_ceil(2)
    }
}

impl EditEngine {
    /// Create new edit engine with default config
    pub fn new() -> Self {
        Self {
            config: EditConfig::default(),
        }
    }

    /// Create edit engine with custom config
    pub fn with_config(config: EditConfig) -> Self {
        Self { config }
    }

    /// Parse SEARCH/REPLACE blocks from LLM-generated string
    ///
    /// Expected format:
    /// ```text
    /// <<<<<<< SEARCH
    /// old content
    /// =======
    /// new content
    /// >>>>>>> REPLACE
    /// ```
    ///
    /// The parser is deliberately forgiving about the search/replace marker
    /// width and about payloads that arrive JSON-wrapped or with literal `\n`
    /// escapes, since those are the most common ways model-generated tool
    /// arguments get mangled in transit.
    pub fn parse_blocks(&self, input: &str) -> Result<Vec<SearchReplaceBlock>> {
        let normalized = normalize_edit_input(input);
        let mut blocks = Vec::new();
        let mut current_search = String::new();
        let mut current_replace = String::new();
        let mut state = ParseState::Init;

        for line in normalized.lines() {
            let trimmed = line.trim();

            match state {
                ParseState::Init => {
                    if is_search_marker(trimmed) {
                        state = ParseState::InSearch;
                    }
                }
                ParseState::InSearch => {
                    if is_separator_marker(trimmed) {
                        state = ParseState::InReplace;
                    } else {
                        if !current_search.is_empty() {
                            current_search.push('\n');
                        }
                        current_search.push_str(line);
                    }
                }
                ParseState::InReplace => {
                    if is_replace_marker(trimmed) {
                        blocks.push(SearchReplaceBlock {
                            search: current_search.clone(),
                            replace: current_replace.clone(),
                        });
                        current_search.clear();
                        current_replace.clear();
                        state = ParseState::Init;
                    } else {
                        if !current_replace.is_empty() {
                            current_replace.push('\n');
                        }
                        current_replace.push_str(line);
                    }
                }
            }
        }

        if state != ParseState::Init {
            return Err(Error::ParseError {
                reason: format!(
                    "Incomplete SEARCH/REPLACE block (state: {:?}). Expected format:\n{}\nReceived input starting with: {}",
                    state,
                    SEARCH_REPLACE_FORMAT_EXAMPLE,
                    input_preview(&normalized)
                ),
            });
        }

        if blocks.is_empty() {
            return Err(Error::ParseError {
                reason: format!(
                    "No SEARCH/REPLACE blocks found in input. Expected one or more blocks in this form:\n{}\nReceived input starting with: {}",
                    SEARCH_REPLACE_FORMAT_EXAMPLE,
                    input_preview(&normalized)
                ),
            });
        }

        Ok(blocks)
    }

    /// Find all occurrences of search text in content using SIMD-accelerated stringzilla
    /// Returns byte positions of all matches
    fn find_all_exact_matches(&self, content: &str, search: &str) -> Vec<usize> {
        if search.is_empty() {
            return vec![0]; // Empty search matches at start
        }

        use stringzilla::stringzilla::StringZillableBinary;

        let mut positions = Vec::new();
        let mut offset = 0;

        while offset < content.len() {
            if let Some(pos) = content[offset..].sz_find(search) {
                let absolute_pos = offset + pos;
                positions.push(absolute_pos);
                // Advance one UTF-8 scalar so overlapping occurrences are
                // still reported as ambiguous (e.g. "aa" in "aaa").
                offset = absolute_pos
                    + content[absolute_pos..]
                        .chars()
                        .next()
                        .map(char::len_utf8)
                        .unwrap_or(1);
            } else {
                break;
            }
        }

        positions
    }

    /// Normalize indentation by converting to a canonical form
    /// Preserves relative indentation but normalizes the base level
    fn normalize_indentation(&self, text: &str) -> String {
        fn leading_whitespace_chars(line: &str) -> usize {
            line.chars().take_while(|ch| ch.is_whitespace()).count()
        }

        fn strip_chars(line: &str, count: usize) -> &str {
            if count == 0 {
                return line;
            }
            let byte = line
                .char_indices()
                .nth(count)
                .map(|(index, _)| index)
                .unwrap_or(line.len());
            &line[byte..]
        }

        let lines: Vec<&str> = text.lines().collect();
        let min_indent = lines
            .iter()
            .filter(|line| !line.trim().is_empty())
            .map(|line| leading_whitespace_chars(line))
            .min()
            .unwrap_or(0);

        lines
            .iter()
            .map(|line| {
                if line.trim().is_empty() {
                    String::new()
                } else {
                    strip_chars(line, min_indent).to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Normalize whitespace (collapse multiple spaces, normalize line endings)
    fn normalize_whitespace(&self, text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn select_fallback_match(&self, matches: Vec<SearchResult>) -> Result<Option<SearchResult>> {
        if matches.is_empty() {
            return Ok(None);
        }
        if matches.len() > 1 && !self.config.allow_ambiguous {
            return Err(Error::AmbiguousMatch {
                count: matches.len(),
                positions: matches.iter().map(|result| result.position).collect(),
            });
        }
        Ok(matches.into_iter().next())
    }

    /// Find a match using multiple strategies with fallback.
    ///
    /// Every fallback strategy is ambiguity-aware: if more than one window
    /// matches and `allow_ambiguous` is false, the caller receives an
    /// `AmbiguousMatch` error instead of a silent first-match edit.
    fn find_match_with_fallback(&self, content: &str, search: &str) -> Result<SearchResult> {
        // Strategy 1: Exact match (SIMD-accelerated)
        let exact_matches = self.find_all_exact_matches(content, search);
        if exact_matches.len() == 1 || (!exact_matches.is_empty() && self.config.allow_ambiguous) {
            return Ok(SearchResult {
                position: exact_matches[0],
                strategy: MatchStrategy::Exact,
                matched_text: search.to_string(),
            });
        }
        if !exact_matches.is_empty() {
            return Err(Error::AmbiguousMatch {
                count: exact_matches.len(),
                positions: exact_matches,
            });
        }

        let spans = line_spans(content);
        let content_lines: Vec<&str> = spans.iter().map(|span| span_text(content, span)).collect();
        let search_line_count = search.lines().count();

        // Strategy 2: Indentation-normalized match
        if self.config.normalize_indentation
            && search_line_count > 0
            && search_line_count <= spans.len()
        {
            let normalized_search = self.normalize_indentation(search);
            let mut matches = Vec::new();

            for index in 0..=content_lines.len() - search_line_count {
                let (comparison, matched, position) =
                    line_window(content, &spans, index, search_line_count);
                if self.normalize_indentation(&comparison) == normalized_search {
                    matches.push(SearchResult {
                        position,
                        strategy: MatchStrategy::IndentationNormalized,
                        matched_text: matched,
                    });
                }
            }

            if let Some(result) = self.select_fallback_match(matches)? {
                return Ok(result);
            }
        }

        // Strategy 3: Whitespace-normalized match
        if self.config.normalize_whitespace && search_line_count > 0 {
            let normalized_search = self.normalize_whitespace(search);
            let mut matches = Vec::new();

            // First try matching with the same line count.
            if search_line_count <= spans.len() {
                for index in 0..=content_lines.len() - search_line_count {
                    let (comparison, matched, position) =
                        line_window(content, &spans, index, search_line_count);
                    if self.normalize_whitespace(&comparison) == normalized_search {
                        matches.push(SearchResult {
                            position,
                            strategy: MatchStrategy::WhitespaceNormalized,
                            matched_text: matched,
                        });
                    }
                }
            }

            // A single-line search may intentionally match a wrapped
            // multi-line value. Bound the window to avoid pathological work.
            if matches.is_empty() && search_line_count == 1 {
                for window_size in 2..=content_lines.len().min(10) {
                    for index in 0..=content_lines.len() - window_size {
                        let (comparison, matched, position) =
                            line_window(content, &spans, index, window_size);
                        if self.normalize_whitespace(&comparison) == normalized_search {
                            matches.push(SearchResult {
                                position,
                                strategy: MatchStrategy::WhitespaceNormalized,
                                matched_text: matched,
                            });
                        }
                    }
                }
            }

            if let Some(result) = self.select_fallback_match(matches)? {
                return Ok(result);
            }
        }

        // Strategy 4: Fuzzy matching with Levenshtein distance
        if self.config.enable_fuzzy_matching
            && let Some(result) = self.find_fuzzy_match(content, search)?
        {
            return Ok(result);
        }

        Err(Error::SearchNotFound(char_prefix(search, 100)))
    }

    /// Find a fuzzy match using Levenshtein distance.
    ///
    /// The best candidate wins when `allow_ambiguous` is set. Otherwise, tied
    /// best candidates are reported as ambiguous rather than silently editing
    /// an arbitrary window.
    fn find_fuzzy_match(&self, content: &str, search: &str) -> Result<Option<SearchResult>> {
        use strsim::levenshtein;

        let spans = line_spans(content);
        let content_lines: Vec<&str> = spans.iter().map(|span| span_text(content, span)).collect();
        let search_lines: Vec<&str> = search.lines().collect();
        let search_line_count = search_lines.len();

        if search_line_count == 0
            || content_lines.is_empty()
            || search_line_count > content_lines.len()
        {
            return Ok(None);
        }

        let search_char_len = search.chars().count();
        let search_histogram = CharHistogram::from_str(search);
        let newline_count = search_line_count - 1;

        let mut best_match: Option<SearchResult> = None;
        let mut tied_matches: Vec<SearchResult> = Vec::new();

        for index in 0..=content_lines.len() - search_line_count {
            let window_lines = &content_lines[index..index + search_line_count];
            let comparison_char_len: usize = window_lines
                .iter()
                .map(|line| {
                    if line.is_ascii() {
                        line.len()
                    } else {
                        line.chars().count()
                    }
                })
                .sum::<usize>()
                + newline_count;

            let len_diff = (comparison_char_len as isize - search_char_len as isize).unsigned_abs();
            if len_diff > self.config.max_levenshtein_distance {
                continue;
            }

            let lower_bound = search_histogram.levenshtein_lower_bound(window_lines);
            if lower_bound > self.config.max_levenshtein_distance {
                continue;
            }

            let (comparison, matched, position) =
                line_window(content, &spans, index, search_line_count);

            let distance = levenshtein(&comparison, search);
            if distance > self.config.max_levenshtein_distance {
                continue;
            }

            let max_len = comparison_char_len.max(search_char_len);
            let similarity = if max_len > 0 {
                1.0 - (distance as f64 / max_len as f64)
            } else {
                1.0
            };
            if similarity < self.config.min_similarity_ratio {
                continue;
            }

            let candidate = SearchResult {
                position,
                strategy: MatchStrategy::Fuzzy {
                    distance,
                    similarity,
                },
                matched_text: matched,
            };

            match &best_match {
                None => best_match = Some(candidate),
                Some(best) => {
                    let best_similarity = match best.strategy {
                        MatchStrategy::Fuzzy { similarity, .. } => similarity,
                        _ => 0.0,
                    };
                    if similarity > best_similarity + f64::EPSILON {
                        best_match = Some(candidate);
                        tied_matches.clear();
                    } else if (similarity - best_similarity).abs() <= f64::EPSILON {
                        tied_matches.push(candidate);
                    }
                }
            }
        }

        let Some(best) = best_match else {
            return Ok(None);
        };

        if !tied_matches.is_empty() && !self.config.allow_ambiguous {
            let mut positions = vec![best.position];
            positions.extend(tied_matches.iter().map(|result| result.position));
            return Err(Error::AmbiguousMatch {
                count: positions.len(),
                positions,
            });
        }

        Ok(Some(best))
    }

    /// Apply SEARCH/REPLACE blocks to content
    pub fn apply_blocks(
        &self,
        content: &str,
        blocks: &[SearchReplaceBlock],
    ) -> Result<(String, Vec<String>, Vec<MatchStrategy>)> {
        let mut rope = Rope::from_str(content);
        let mut warnings = Vec::new();
        let mut strategies = Vec::new();
        let line_ending = dominant_line_ending(content);

        for (idx, block) in blocks.iter().enumerate() {
            // Convert rope to string for searching
            let current_content = rope.to_string();

            if block.search.is_empty() && !current_content.is_empty() {
                return Err(Error::InvalidInput {
                    message: "SEARCH block cannot be empty for a non-empty file; provide context lines to match".into(),
                });
            }

            // Find match using fallback strategies
            let search_result = self
                .find_match_with_fallback(&current_content, &block.search)
                .map_err(|error| match error {
                    Error::AmbiguousMatch { .. } | Error::SearchNotFound(_) => error,
                    other => Error::Other(format!("Block {} failed: {}", idx + 1, other)),
                })?;

            // Add warning if not exact match
            match &search_result.strategy {
                MatchStrategy::Exact => {}
                MatchStrategy::IndentationNormalized => {
                    warnings.push(format!(
                        "Block {}: Used indentation-normalized matching",
                        idx + 1
                    ));
                }
                MatchStrategy::WhitespaceNormalized => {
                    warnings.push(format!(
                        "Block {}: Used whitespace-normalized matching",
                        idx + 1
                    ));
                }
                MatchStrategy::Fuzzy {
                    distance,
                    similarity,
                } => {
                    warnings.push(format!(
                        "Block {}: Used fuzzy matching (distance: {}, similarity: {:.1}%)",
                        idx + 1,
                        distance,
                        similarity * 100.0
                    ));
                }
            }

            let adjusted_replacement =
                if matches!(search_result.strategy, MatchStrategy::IndentationNormalized) {
                    reindent_replacement(&block.replace, &search_result.matched_text, &block.search)
                } else {
                    block.replace.clone()
                };

            strategies.push(search_result.strategy);

            let match_end = search_result.position + search_result.matched_text.len();
            if !current_content.is_char_boundary(search_result.position)
                || !current_content.is_char_boundary(match_end)
            {
                return Err(Error::Other(format!(
                    "Block {} produced an invalid UTF-8 match boundary",
                    idx + 1
                )));
            }

            // Ropey addresses text by char index; convert the validated byte span.
            let char_pos = rope.byte_to_char(search_result.position);
            let char_end = rope.byte_to_char(match_end);
            rope.remove(char_pos..char_end);

            // Insert new content, preserving the file's dominant line ending.
            let replacement = apply_line_ending(&adjusted_replacement, line_ending);
            rope.insert(char_pos, &replacement);
        }

        Ok((rope.to_string(), warnings, strategies))
    }

    /// Apply edits with full result metadata
    pub fn apply_edits(
        &self,
        content: &str,
        blocks: &[SearchReplaceBlock],
        dry_run: bool,
    ) -> Result<EditResult> {
        self.apply_edits_with_content(content, blocks, dry_run)
            .map(|(result, _)| result)
    }

    /// Apply edits once and return both their metadata and resulting content.
    ///
    /// Callers that persist a non-dry-run edit should write the returned
    /// content so validation and persistence use exactly the same result.
    pub fn apply_edits_with_content(
        &self,
        content: &str,
        blocks: &[SearchReplaceBlock],
        dry_run: bool,
    ) -> Result<(EditResult, String)> {
        let old_hash = compute_hash(content);

        // Apply blocks to get new content and metadata
        let (new_content, warnings, strategies) = self.apply_blocks(content, blocks)?;

        // Generate diff preview if dry run
        let diff_preview = if dry_run {
            Some(self.generate_unified_diff(content, &new_content))
        } else {
            None
        };

        let new_hash = compute_hash(&new_content);

        let result = EditResult {
            success: true,
            old_hash,
            new_hash,
            blocks_applied: blocks.len(),
            total_blocks: blocks.len(),
            diff_preview,
            warnings,
            match_strategies: strategies,
        };

        Ok((result, new_content))
    }

    /// Insert text before a 1-indexed line.
    ///
    /// `line` must be in `1..=line_count + 1`; `line_count + 1` appends at
    /// end of file. The inserted text is normalized to the file's dominant
    /// line ending and separated from the following line so the original
    /// content is never joined onto the inserted text.
    pub fn insert_at_line(&self, content: &str, line: usize, insertion: &str) -> Result<String> {
        let spans = line_spans(content);
        let line_count = spans.len();
        if line == 0 || line > line_count + 1 {
            return Err(Error::InvalidInput {
                message: format!(
                    "line {} is out of range: expected 1..={} (1-indexed; {} appends at end of file)",
                    line,
                    line_count + 1,
                    line_count + 1
                ),
            });
        }

        let eol = match dominant_line_ending(content) {
            LineEndingStyle::Crlf => "\r\n",
            LineEndingStyle::Lf | LineEndingStyle::Unchanged => "\n",
        };
        let normalized = if eol == "\r\n" {
            apply_line_ending(insertion, LineEndingStyle::Crlf)
        } else {
            apply_line_ending(insertion, LineEndingStyle::Lf)
        };

        let mut result = String::with_capacity(content.len() + normalized.len() + eol.len());
        if line <= line_count {
            let offset = spans[line - 1].start;
            result.push_str(&content[..offset]);
            result.push_str(&normalized);
            if !normalized.ends_with('\n') {
                result.push_str(eol);
            }
            result.push_str(&content[offset..]);
        } else {
            result.push_str(content);
            if !content.is_empty() && !content.ends_with('\n') {
                result.push_str(eol);
            }
            result.push_str(&normalized);
        }
        Ok(result)
    }

    /// Generate a proper unified diff using diffy
    fn generate_unified_diff(&self, old: &str, new: &str) -> String {
        use diffy::create_patch;
        let patch = create_patch(old, new);
        patch.to_string()
    }

    /// Perform a conflict-free 3-way merge using `reconcile-text`.
    ///
    /// Both sides' edits are preserved and reconciled at line granularity.
    /// `MergeResult::conflicts` is retained for API compatibility and is zero
    /// for a successful reconciliation; semantic conflicts still require
    /// tests/review.
    pub fn three_way_merge(&self, base: &str, ours: &str, theirs: &str) -> Result<MergeResult> {
        let base_hash = compute_hash(base);
        let left = reconcile_text::TextWithCursors::from(ours);
        let right = reconcile_text::TextWithCursors::from(theirs);
        let merged = reconcile_text::reconcile(
            base,
            &left,
            &right,
            &*reconcile_text::BuiltinTokenizer::Line,
        )
        .apply()
        .text();
        let new_hash = compute_hash(&merged);

        Ok(MergeResult {
            success: true,
            merged_content: merged,
            conflicts: 0,
            conflict_regions: Vec::new(),
            base_hash,
            new_hash,
        })
    }

    /// Apply a unified diff patch using diffy
    pub fn apply_patch(&self, content: &str, patch_str: &str) -> Result<String> {
        use diffy::{Patch, apply};

        let patch: Patch<'_, str> = Patch::from_str(patch_str).map_err(|e| Error::ParseError {
            reason: format!("Failed to parse patch: {}", e),
        })?;

        apply(content, &patch).map_err(|e| Error::Other(format!("Failed to apply patch: {}", e)))
    }

    /// Create a unified diff patch
    pub fn create_patch(&self, old: &str, new: &str, path: &str) -> String {
        use diffy::create_patch;

        let patch = create_patch(old, new);
        let rendered = patch.to_string();
        // `diffy` renders default `original`/`modified` labels. Replace just
        // those two header lines with the caller's path.
        let body = rendered
            .strip_prefix("--- original\n+++ modified\n")
            .unwrap_or(&rendered);
        format!("--- a/{path}\n+++ b/{path}\n{body}")
    }
}

impl Default for EditEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// Parse state machine
fn is_search_marker(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("<<<") else {
        return false;
    };
    let rest = rest.trim_start_matches('<').trim();
    rest == "SEARCH" || rest.starts_with("SEARCH ")
}

fn is_separator_marker(line: &str) -> bool {
    // Keep the documented width exactly: short `===`/`====` lines are common
    // in real file content (Markdown/reStructuredText), so only the standard
    // seven-character marker is safe to treat as a block separator.
    line.len() == 7 && line.chars().all(|ch| ch == '=')
}

fn is_replace_marker(line: &str) -> bool {
    let Some(rest) = line.strip_prefix(">>>") else {
        return false;
    };
    let rest = rest.trim_start_matches('>').trim();
    rest == "REPLACE" || rest.starts_with("REPLACE ")
}

fn input_preview(input: &str) -> String {
    let first_line = input.lines().next().unwrap_or("");
    let mut preview: String = first_line.chars().take(120).collect();
    if first_line.chars().count() > 120 {
        preview.push('…');
    }
    if preview.is_empty() {
        "<empty>".to_string()
    } else {
        format!("{:?}", preview)
    }
}

/// Normalize transport-shaped input before line parsing.
fn normalize_edit_input(input: &str) -> String {
    normalize_edit_input_inner(input, 0)
}

fn normalize_edit_input_inner(input: &str, depth: usize) -> String {
    if depth > 3 {
        return input.to_string();
    }

    let trimmed = input.trim();
    let looks_like_json = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('"') && trimmed.ends_with('"'));
    if looks_like_json
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(nested) = find_edit_payload(&value)
        && nested != input
    {
        return normalize_edit_input_inner(&nested, depth + 1);
    }

    // A model may emit the whole block as an escaped JSON string. In that
    // case there are no real newlines and the markers can never match.
    if !input.contains('\n') && input.contains("\\n") {
        return input
            .replace("\\r\\n", "\n")
            .replace("\\n", "\n")
            .replace("\\t", "\t");
    }

    input.to_string()
}

/// Find the string most likely to contain the edit block in a JSON wrapper.
fn find_edit_payload(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Object(map) => {
            for key in ["edits", "edit", "input", "content", "text", "patch"] {
                if let Some(text) = map.get(key).and_then(|v| v.as_str()) {
                    return Some(text.to_string());
                }
            }
            map.values().find_map(find_edit_payload)
        }
        serde_json::Value::Array(items) => items.iter().find_map(find_edit_payload),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ParseState {
    Init,
    InSearch,
    InReplace,
}

/// Compute SHA-256 hash of content (with Unicode NFC normalization)
pub fn compute_hash(content: &str) -> String {
    let normalized: String = content.nfc().collect();
    let hash = Sha256::digest(normalized.as_bytes());
    hash.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Snapshot for history/rollback
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// Content hash
    pub hash: String,
    /// Timestamp
    pub timestamp: SystemTime,
    /// Optional message
    pub message: Option<String>,
    /// Content (using imbl for efficient cloning)
    rope: Rope,
}

/// History manager for rollback support
pub struct HistoryManager {
    /// History stored as snapshots (imbl Vector for structural sharing)
    history: Vector<Snapshot>,
}

impl HistoryManager {
    /// Create new history manager
    pub fn new() -> Self {
        Self {
            history: Vector::new(),
        }
    }

    /// Create a snapshot
    pub fn snapshot(&mut self, content: &str, message: Option<String>) -> String {
        let rope = Rope::from_str(content);
        let hash = compute_hash(content);

        let snapshot = Snapshot {
            hash: hash.clone(),
            timestamp: SystemTime::now(),
            message,
            rope,
        };

        self.history.push_back(snapshot);
        hash
    }

    /// Rollback to a specific snapshot by hash
    pub fn rollback_to(&self, hash: &str) -> Result<String> {
        for snapshot in self.history.iter() {
            if snapshot.hash == hash {
                return Ok(snapshot.rope.to_string());
            }
        }

        Err(Error::SnapshotNotFound(hash.to_string()))
    }

    /// List all snapshots
    pub fn list_snapshots(&self) -> Vec<SnapshotInfo> {
        self.history
            .iter()
            .map(|s| SnapshotInfo {
                hash: s.hash.clone(),
                timestamp: s.timestamp,
                message: s.message.clone(),
            })
            .collect()
    }

    /// Get the number of snapshots
    pub fn len(&self) -> usize {
        self.history.len()
    }

    /// Check if history is empty
    pub fn is_empty(&self) -> bool {
        self.history.is_empty()
    }

    /// Clear all snapshots
    pub fn clear(&mut self) {
        self.history = Vector::new();
    }
}

impl Default for HistoryManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Snapshot metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotInfo {
    pub hash: String,
    pub timestamp: SystemTime,
    pub message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_single_block() {
        let engine = EditEngine::new();
        let input = r#"<<<<<<< SEARCH
old content
=======
new content
>>>>>>> REPLACE"#;

        let blocks = engine.parse_blocks(input).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].search, "old content");
        assert_eq!(blocks[0].replace, "new content");
    }

    #[test]
    fn test_parse_block_tolerates_marker_width_and_code_fences() {
        let engine = EditEngine::new();
        let input = "```text\n<<<<<< SEARCH\nold\n=======\nnew\n>>>>>> REPLACE\n```\n";
        let blocks = engine.parse_blocks(input).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].search, "old");
        assert_eq!(blocks[0].replace, "new");
    }

    #[test]
    fn test_parse_block_unescapes_double_encoded_newlines() {
        let engine = EditEngine::new();
        let input = r"<<<<<<< SEARCH\nold line\n=======\nnew line\n>>>>>>> REPLACE";
        let blocks = engine.parse_blocks(input).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].search, "old line");
        assert_eq!(blocks[0].replace, "new line");
    }

    #[test]
    fn test_parse_block_unwraps_nested_edits_json() {
        let engine = EditEngine::new();
        let input = r#"{"edits": "<<<<<<< SEARCH\nold line\n=======\nnew line\n>>>>>>> REPLACE"}"#;
        let blocks = engine.parse_blocks(input).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].search, "old line");
        assert_eq!(blocks[0].replace, "new line");
    }

    #[test]
    fn test_parse_error_teaches_format() {
        let engine = EditEngine::new();
        let error = engine
            .parse_blocks("{not an edit}")
            .unwrap_err()
            .to_string();
        assert!(error.contains("<<<<<<< SEARCH"));
        assert!(error.contains(">>>>>>> REPLACE"));
        assert!(error.contains("{not an edit}"));
    }

    #[test]
    fn test_insert_at_line_beginning_middle_and_append() {
        let engine = EditEngine::new();
        let content = "one\ntwo\nthree";
        assert_eq!(
            engine.insert_at_line(content, 1, "zero").unwrap(),
            "zero\none\ntwo\nthree"
        );
        assert_eq!(
            engine.insert_at_line(content, 2, "one and a half").unwrap(),
            "one\none and a half\ntwo\nthree"
        );
        assert_eq!(
            engine.insert_at_line(content, 4, "four").unwrap(),
            "one\ntwo\nthree\nfour"
        );
    }

    #[test]
    fn test_insert_at_line_preserves_crlf_and_validates_range() {
        let engine = EditEngine::new();
        assert_eq!(
            engine.insert_at_line("a\r\nb", 2, "x\ny").unwrap(),
            "a\r\nx\r\ny\r\nb"
        );
        let error = engine.insert_at_line("a", 3, "x").unwrap_err().to_string();
        assert!(error.contains("out of range"));
    }

    #[test]
    fn test_exact_match() {
        let engine = EditEngine::new();
        let content = "Hello world\nThis is a test\nGoodbye world";
        let search = "This is a test";

        let result = engine.find_match_with_fallback(content, search).unwrap();
        assert!(matches!(result.strategy, MatchStrategy::Exact));
    }

    #[test]
    fn test_overlapping_exact_matches_are_ambiguous() {
        let engine = EditEngine::new();
        match engine.find_match_with_fallback("aaa", "aa") {
            Err(Error::AmbiguousMatch { count, positions }) => {
                assert_eq!(count, 2);
                assert_eq!(positions, vec![0, 1]);
            }
            other => panic!("expected overlapping matches to be ambiguous, got {other:?}"),
        }
    }

    #[test]
    fn test_indentation_normalized_match() {
        let engine = EditEngine::new();
        let content = "    function foo() {\n        return 42;\n    }";
        let search = "function foo() {\n    return 42;\n}";

        let result = engine.find_match_with_fallback(content, search).unwrap();
        assert!(matches!(
            result.strategy,
            MatchStrategy::IndentationNormalized
        ));
    }

    #[test]
    fn test_whitespace_normalized_match() {
        let engine = EditEngine::new();
        let content = "function   foo()  {\nreturn   42;\n}";
        let search = "function foo() { return 42; }";

        let result = engine.find_match_with_fallback(content, search).unwrap();
        assert!(matches!(
            result.strategy,
            MatchStrategy::WhitespaceNormalized
        ));
    }

    #[test]
    fn test_fuzzy_match() {
        let engine = EditEngine::new();
        let content = "function foo() {\n    return 42;\n}";
        let search = "function foo() {\n    return 43;\n}"; // One char difference

        let result = engine.find_match_with_fallback(content, search).unwrap();
        assert!(matches!(result.strategy, MatchStrategy::Fuzzy { .. }));
    }

    #[test]
    fn test_fuzzy_match_does_not_require_common_prefix() {
        let engine = EditEngine::new();
        let result = engine
            .find_match_with_fallback("hello world", "xello world")
            .unwrap();
        assert!(matches!(result.strategy, MatchStrategy::Fuzzy { .. }));
        assert_eq!(result.matched_text, "hello world");
    }

    #[test]
    fn test_ambiguous_match_fails() {
        let engine = EditEngine::new();
        let content = "test\ntest\ntest";
        let search = "test";

        let result = engine.find_match_with_fallback(content, search);
        assert!(result.is_err());
        match result {
            Err(Error::AmbiguousMatch { count, .. }) => {
                assert_eq!(count, 3);
            }
            _ => panic!("Expected AmbiguousMatch error"),
        }
    }

    #[test]
    fn test_apply_single_edit() {
        let engine = EditEngine::new();
        let content = "Hello world\nThis is a test\nGoodbye world";
        let block = SearchReplaceBlock {
            search: "This is a test".to_string(),
            replace: "This is modified".to_string(),
        };

        let (result, _warnings, _strategies) = engine.apply_blocks(content, &[block]).unwrap();
        assert!(result.contains("This is modified"));
        assert!(!result.contains("This is a test"));
    }

    #[test]
    fn test_apply_edits_with_content_returns_validated_result() {
        let engine = EditEngine::new();
        let block = SearchReplaceBlock {
            search: "old".to_string(),
            replace: "new".to_string(),
        };

        let (result, content) = engine
            .apply_edits_with_content("old", &[block], false)
            .unwrap();

        assert!(result.success);
        assert_eq!(content, "new");
        assert_eq!(result.new_hash, compute_hash(&content));
    }

    #[test]
    fn test_three_way_merge_clean() {
        let engine = EditEngine::new();
        let base = "line1\nline2\nline3";
        let ours = "line1\nline2 modified\nline3";
        let theirs = "line1\nline2\nline3 changed";

        let result = engine.three_way_merge(base, ours, theirs).unwrap();
        assert!(result.success);
        assert_eq!(result.conflicts, 0);
    }

    #[test]
    fn test_unified_diff() {
        let engine = EditEngine::new();
        let old = "line1\nline2\nline3";
        let new = "line1\nline2 modified\nline3";

        let diff = engine.generate_unified_diff(old, new);
        assert!(diff.contains("-line2"));
        assert!(diff.contains("+line2 modified"));
    }

    #[test]
    fn test_history_snapshot_and_rollback() {
        let mut history = HistoryManager::new();

        let content1 = "original";
        let hash1 = history.snapshot(content1, Some("First version".to_string()));

        let content2 = "modified";
        let _hash2 = history.snapshot(content2, Some("Second version".to_string()));

        assert_eq!(history.len(), 2);

        // Rollback to first version
        let restored = history.rollback_to(&hash1).unwrap();
        assert_eq!(restored, content1);
    }

    #[test]
    fn test_multiple_sequential_edits() {
        let engine = EditEngine::new();
        let content = "first\nsecond\nthird";
        let blocks = vec![
            SearchReplaceBlock {
                search: "first".to_string(),
                replace: "1st".to_string(),
            },
            SearchReplaceBlock {
                search: "second".to_string(),
                replace: "2nd".to_string(),
            },
        ];

        let (result, _warnings, _strategies) = engine.apply_blocks(content, &blocks).unwrap();
        assert!(result.contains("1st"));
        assert!(result.contains("2nd"));
        assert!(result.contains("third"));
    }

    #[test]
    fn test_unicode_content() {
        let engine = EditEngine::new();
        let content = "Hello 世界 🌍";
        let block = SearchReplaceBlock {
            search: "世界".to_string(),
            replace: "World".to_string(),
        };

        let (result, _, _) = engine.apply_blocks(content, &[block]).unwrap();
        assert!(result.contains("Hello World 🌍"));
        assert!(!result.contains("世界"));
    }

    #[test]
    fn test_multiline_search_replace() {
        let engine = EditEngine::new();
        let content = "line 1\nline 2\nline 3\nline 4";
        let block = SearchReplaceBlock {
            search: "line 2\nline 3".to_string(),
            replace: "replaced lines".to_string(),
        };

        let (result, _, _) = engine.apply_blocks(content, &[block]).unwrap();
        assert!(result.contains("line 1"));
        assert!(result.contains("replaced lines"));
        assert!(result.contains("line 4"));
        assert!(!result.contains("line 2"));
        assert!(!result.contains("line 3"));
    }

    #[test]
    fn test_normalize_indentation() {
        let engine = EditEngine::new();
        let text = "    line1\n    line2\n        line3";
        let normalized = engine.normalize_indentation(text);
        assert_eq!(normalized, "line1\nline2\n    line3");
    }

    #[test]
    fn test_normalize_indentation_is_char_boundary_safe() {
        let engine = EditEngine::new();
        let normalized = engine.normalize_indentation("\u{2003}foo\n bar");
        assert_eq!(normalized, "foo\nbar");
    }

    #[test]
    fn test_crlf_fallback_match_uses_real_byte_offsets() {
        let engine = EditEngine::new();
        let content = "fn main() {\r\n    let x = 1;\r\n    println!(\"{}\", x);\r\n}\r\n";
        let block = SearchReplaceBlock {
            search: "    let x = 1;\n    println!(\"{}\", x);".to_string(),
            replace: "    let y = 2;\n    println!(\"{}\", y);".to_string(),
        };

        let (result, _, strategies) = engine.apply_blocks(content, &[block]).unwrap();
        assert!(matches!(
            strategies[0],
            MatchStrategy::IndentationNormalized
        ));
        assert_eq!(
            result,
            "fn main() {\r\n    let y = 2;\r\n    println!(\"{}\", y);\r\n}\r\n"
        );
    }

    #[test]
    fn test_indentation_fallback_rejects_ambiguous_matches() {
        let engine = EditEngine::new();
        let content = "if first {\n        run();\n}\nif second {\n        run();\n}\n";
        let block = SearchReplaceBlock {
            search: "    run();".to_string(),
            replace: "    stop();".to_string(),
        };

        assert!(matches!(
            engine.apply_blocks(content, &[block]),
            Err(Error::AmbiguousMatch { count: 2, .. })
        ));
    }

    #[test]
    fn test_whitespace_fallback_rejects_ambiguous_matches() {
        let engine = EditEngine::new();
        let content = "header\na  b\nmiddle\na\tb\nfooter";
        let block = SearchReplaceBlock {
            search: "a b".to_string(),
            replace: "c".to_string(),
        };

        assert!(matches!(
            engine.apply_blocks(content, &[block]),
            Err(Error::AmbiguousMatch { count: 2, .. })
        ));
    }

    #[test]
    fn test_fuzzy_fallback_rejects_tied_matches() {
        let engine = EditEngine::new();
        let content = "hello worle\nhello worlf";
        let block = SearchReplaceBlock {
            search: "hello world".to_string(),
            replace: "goodbye".to_string(),
        };

        assert!(matches!(
            engine.apply_blocks(content, &[block]),
            Err(Error::AmbiguousMatch { count: 2, .. })
        ));
    }

    #[test]
    fn test_indentation_reindent_increase_python_block() {
        let engine = EditEngine::new();
        let content = "\
class Runner:
    def run(self):
        if ready:
            start()

            finish()
";
        let block = SearchReplaceBlock {
            search: "    if ready:\n        start()\n\n        finish()".to_string(),
            replace: "    if ready:\n        prepare()\n\n        finish()".to_string(),
        };

        let (result, _, strategies) = engine.apply_blocks(content, &[block]).unwrap();
        assert_eq!(strategies, vec![MatchStrategy::IndentationNormalized]);
        assert_eq!(
            result,
            "\
class Runner:
    def run(self):
        if ready:
            prepare()

            finish()
"
        );
    }

    #[test]
    fn test_indentation_reindent_decrease_rust_block() {
        let engine = EditEngine::new();
        let content = "fn main() {\n  if cond {\n    alpha();\n  }\n}\n";
        let block = SearchReplaceBlock {
            search: "    if cond {\n      alpha();\n    }".to_string(),
            replace: "    if cond {\n      beta();\n      gamma();\n    }".to_string(),
        };

        let (result, _, strategies) = engine.apply_blocks(content, &[block]).unwrap();
        assert_eq!(strategies, vec![MatchStrategy::IndentationNormalized]);
        assert_eq!(
            result,
            "fn main() {\n  if cond {\n    beta();\n    gamma();\n  }\n}\n"
        );
    }

    #[test]
    fn test_indentation_reindent_preserves_tabs_and_blank_lines() {
        let engine = EditEngine::new();
        let content = "func main() {\n\t\tif ok {\n\t\t\twork()\n\n\t\t\tdone()\n\t\t}\n}\n";
        let block = SearchReplaceBlock {
            search: "\tif ok {\n\t\twork()\n\n\t\tdone()\n\t}".to_string(),
            replace: "\tif ok {\n\t\tstep()\n\n\t\tdone()\n\t}".to_string(),
        };

        let (result, _, strategies) = engine.apply_blocks(content, &[block]).unwrap();
        assert_eq!(strategies, vec![MatchStrategy::IndentationNormalized]);
        assert_eq!(
            result,
            "func main() {\n\t\tif ok {\n\t\t\tstep()\n\n\t\t\tdone()\n\t\t}\n}\n"
        );
    }

    #[test]
    fn test_reindent_replacement_preserves_zero_delta_and_relative_indent() {
        // Zero-delta match must be left untouched.
        let untouched = reindent_replacement(
            "    alpha()\r\n        beta()",
            "    old()\r\n        other()",
            "    old()\n        other()",
        );
        assert_eq!(untouched, "    alpha()\r\n        beta()");

        // When replace has a line with less leading whitespace than the delta,
        // strip only the common leading whitespace matching the delta.
        let decreased = reindent_replacement(
            "  first()\n      second()",
            "  old()\n      other()",
            "      old()\n          other()",
        );
        assert_eq!(decreased, "first()\n    second()");

        // When replace has a top-level line with no leading whitespace,
        // relative indentation is still preserved.
        let zero_common = reindent_replacement("first()\n    second()", "  old()", "    old()");
        assert_eq!(zero_common, "first()\n    second()");

        // Mixed tabs/spaces replacement swaps prefix while keeping relative indent.
        let mixed = reindent_replacement(
            "    alpha()\n        beta()",
            "\told()\n\t    other()",
            "    old()\n        other()",
        );
        assert_eq!(mixed, "\talpha()\n\t    beta()");
    }

    #[test]
    fn test_empty_search_guard() {
        let engine = EditEngine::new();
        let block = SearchReplaceBlock {
            search: String::new(),
            replace: "hello".to_string(),
        };

        let (empty_result, _, strategies) = engine
            .apply_blocks("", std::slice::from_ref(&block))
            .unwrap();
        assert_eq!(empty_result, "hello");
        assert!(strategies[0].is_exact());

        let err = engine
            .apply_blocks("existing content", &[block])
            .unwrap_err();
        assert!(matches!(err, Error::InvalidInput { .. }));
        assert_eq!(err.code(), "INVALID_INPUT");
        assert!(err.is_client_error());
    }

    #[test]
    fn test_exact_only_config_and_match_strategy_is_exact() {
        let engine = EditEngine::with_config(EditConfig::exact_only());
        assert!(MatchStrategy::Exact.is_exact());
        assert!(!MatchStrategy::IndentationNormalized.is_exact());
        assert!(!MatchStrategy::WhitespaceNormalized.is_exact());
        assert!(
            !MatchStrategy::Fuzzy {
                distance: 1,
                similarity: 0.9,
            }
            .is_exact()
        );

        let indent_block = SearchReplaceBlock {
            search: "return 42;".to_string(),
            replace: "return 99;".to_string(),
        };
        let (res, _, strategies) = engine
            .apply_blocks("    return 42;\n", &[indent_block])
            .unwrap();
        assert_eq!(res, "    return 99;\n");
        assert!(strategies[0].is_exact());

        let fuzzy_block = SearchReplaceBlock {
            search: "function foo() {\n    return 43;\n}".to_string(),
            replace: "replaced".to_string(),
        };
        assert!(matches!(
            engine.apply_blocks("function foo() {\n    return 42;\n}", &[fuzzy_block]),
            Err(Error::SearchNotFound(_))
        ));
    }

    #[test]
    fn test_fuzzy_lower_bound_matches_large_and_unicode_content() {
        let engine = EditEngine::new();
        let mut lines: Vec<String> = (0..3000)
            .map(|i| format!("let value_{i:04} = compute_metric({i});"))
            .collect();
        lines[2450] = "let target_item = calculate_result(42);".to_string();
        let content = lines.join("\n");

        let search = "let target_item = calculatx_result(42);";
        let result = engine.find_match_with_fallback(&content, search).unwrap();
        assert!(matches!(
            result.strategy,
            MatchStrategy::Fuzzy { distance: 1, .. }
        ));
        assert_eq!(
            result.matched_text,
            "let target_item = calculate_result(42);"
        );

        let uni_content = "alpha\nこんにちは世界\nomega";
        let uni_result = engine
            .find_match_with_fallback(uni_content, "こんにちは世外")
            .unwrap();
        assert!(matches!(
            uni_result.strategy,
            MatchStrategy::Fuzzy { distance: 1, .. }
        ));
        assert_eq!(uni_result.matched_text, "こんにちは世界");
    }

    #[test]
    fn test_char_histogram_lower_bound_is_sound() {
        let cases = [
            ("", ""),
            ("abc", "def"),
            ("ab", "abc"),
            ("abc", "acb"),
            ("hello world", "xello world"),
            ("a\nb\nc", "a\nx\nc"),
            ("こんにちは", "こんちには"),
        ];
        for (a, b) in cases {
            let hist = CharHistogram::from_str(a);
            let lines: Vec<&str> = if b.is_empty() {
                vec![]
            } else {
                b.split('\n').collect()
            };
            let lb = hist.levenshtein_lower_bound(&lines);
            let exact = strsim::levenshtein(a, b);
            assert!(
                lb <= exact,
                "lower bound {lb} exceeded exact distance {exact} for ({a:?}, {b:?})"
            );
        }
    }

    #[test]
    fn test_diff_stats() {
        assert_eq!(
            diff_stats("a\nb\nc\n", "a\nb\nc\n"),
            DiffStats {
                lines_added: 0,
                lines_removed: 0,
                hunks: 0,
            }
        );
        assert_eq!(
            diff_stats("a\nb\nc\n", "a\nB\nc\nd\n"),
            DiffStats {
                lines_added: 2,
                lines_removed: 1,
                hunks: 1,
            }
        );
    }
}
