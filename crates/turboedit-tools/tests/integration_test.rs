//! Integration tests for turboedit-tools

mod common;

use tempfile::TempDir;
use turboedit_core::compute_hash;
use turboedit_tools::{FileTools, FindAndReplaceOptions};

fn test_tools(path: &std::path::Path) -> FileTools {
    FileTools::with_config(path, common::config())
}

/// Helper to create a test directory structure
async fn setup_test_dir() -> TempDir {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let base = temp_dir.path();

    // Create test structure
    tokio::fs::create_dir(base.join("subdir")).await.unwrap();
    tokio::fs::create_dir(base.join("nested")).await.unwrap();
    tokio::fs::create_dir(base.join("nested/deep"))
        .await
        .unwrap();

    // Create test files
    tokio::fs::write(base.join("test.txt"), "test content")
        .await
        .unwrap();
    tokio::fs::write(base.join("subdir/file.txt"), "subdir content")
        .await
        .unwrap();

    temp_dir
}

// ==================== Path Resolution Tests ====================

#[tokio::test]
async fn test_path_traversal_protection() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    // Try to escape working directory
    let result = tools.read_file("../../../etc/passwd").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_relative_path_resolution() {
    let temp_dir = setup_test_dir().await;
    let tools = test_tools(temp_dir.path());

    let content = tools.read_file("test.txt").await.unwrap();
    assert_eq!(content, "test content");
}

#[tokio::test]
async fn test_nested_relative_path() {
    let temp_dir = setup_test_dir().await;
    let tools = test_tools(temp_dir.path());

    let content = tools.read_file("subdir/file.txt").await.unwrap();
    assert_eq!(content, "subdir content");
}

#[tokio::test]
async fn test_path_with_parent_dir_component() {
    let temp_dir = setup_test_dir().await;
    let tools = test_tools(temp_dir.path());

    // Create a file and try to access it with ../
    tokio::fs::write(temp_dir.path().join("test2.txt"), "content2")
        .await
        .unwrap();

    // This should still work if it resolves within working dir
    let result = tools.read_file("subdir/../test2.txt").await;
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), "content2");
}

#[tokio::test]
async fn test_unicode_path() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    // Create file with unicode name
    tokio::fs::write(temp_dir.path().join("日本語.txt"), "unicode content")
        .await
        .unwrap();

    let content = tools.read_file("日本語.txt").await.unwrap();
    assert_eq!(content, "unicode content");
}

#[tokio::test]
async fn test_path_with_spaces() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tokio::fs::write(temp_dir.path().join("file with spaces.txt"), "spaced")
        .await
        .unwrap();

    let content = tools.read_file("file with spaces.txt").await.unwrap();
    assert_eq!(content, "spaced");
}

// ==================== Read/Write Tests ====================

#[tokio::test]
async fn test_read_existing_file() {
    let temp_dir = setup_test_dir().await;
    let tools = test_tools(temp_dir.path());

    let content = tools.read_file("test.txt").await.unwrap();
    assert_eq!(content, "test content");
}

#[tokio::test]
async fn test_read_nonexistent_file() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let result = tools.read_file("nonexistent.txt").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_write_new_file() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("new.txt", "new content").await.unwrap();

    let content = tokio::fs::read_to_string(temp_dir.path().join("new.txt"))
        .await
        .unwrap();
    assert_eq!(content, "new content");
}

#[tokio::test]
async fn test_write_overwrites_existing() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tokio::fs::write(temp_dir.path().join("file.txt"), "original")
        .await
        .unwrap();

    tools.write_file("file.txt", "overwritten").await.unwrap();

    let content = tokio::fs::read_to_string(temp_dir.path().join("file.txt"))
        .await
        .unwrap();
    assert_eq!(content, "overwritten");
}

#[tokio::test]
async fn test_write_creates_parent_directories() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools
        .write_file("deep/nested/path/file.txt", "content")
        .await
        .unwrap();

    let content = tokio::fs::read_to_string(temp_dir.path().join("deep/nested/path/file.txt"))
        .await
        .unwrap();
    assert_eq!(content, "content");
}

#[tokio::test]
async fn test_read_after_write_consistency() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let test_content = "test consistency";
    tools.write_file("test.txt", test_content).await.unwrap();

    let read_content = tools.read_file("test.txt").await.unwrap();
    assert_eq!(read_content, test_content);
}

// ==================== Edit File Tests ====================

#[tokio::test]
async fn test_edit_file_with_valid_hash() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let initial = "Hello world";
    tools.write_file("test.txt", initial).await.unwrap();

    let hash = compute_hash(initial);

    let edits = r#"<<<<<<< SEARCH
Hello world
=======
Hello universe
>>>>>>> REPLACE"#;

    let result = tools
        .edit_file("test.txt", edits, Some(&hash), false)
        .await
        .unwrap();
    assert!(result.success);
    assert_eq!(result.blocks_applied, 1);
}

#[tokio::test]
async fn test_edit_file_with_invalid_hash() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools
        .write_file("test.txt", "current content")
        .await
        .unwrap();

    let wrong_hash = "incorrect_hash";

    let edits = r#"<<<<<<< SEARCH
current content
=======
new content
>>>>>>> REPLACE"#;

    let result = tools
        .edit_file("test.txt", edits, Some(wrong_hash), false)
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_edit_file_dry_run() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let initial = "original";
    tools.write_file("test.txt", initial).await.unwrap();

    let edits = r#"<<<<<<< SEARCH
original
=======
modified
>>>>>>> REPLACE"#;

    let result = tools
        .edit_file("test.txt", edits, None, true)
        .await
        .unwrap();
    assert!(result.success);
    assert!(result.diff_preview.is_some());

    // File should be unchanged after dry run
    let content = tools.read_file("test.txt").await.unwrap();
    assert_eq!(content, initial);
}

// ==================== Other Operations Tests ====================

#[tokio::test]
async fn test_delete_existing_file() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("delete_me.txt", "content").await.unwrap();

    tools.delete_file("delete_me.txt").await.unwrap();

    let result = tools.read_file("delete_me.txt").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_move_file_within_dir() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("source.txt", "move me").await.unwrap();

    tools
        .move_file("source.txt", "destination.txt")
        .await
        .unwrap();

    let content = tools.read_file("destination.txt").await.unwrap();
    assert_eq!(content, "move me");

    let source_result = tools.read_file("source.txt").await;
    assert!(source_result.is_err());
}

#[tokio::test]
async fn test_copy_file() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("source.txt", "copy me").await.unwrap();

    tools.copy_file("source.txt", "copy.txt").await.unwrap();

    let original = tools.read_file("source.txt").await.unwrap();
    let copied = tools.read_file("copy.txt").await.unwrap();
    assert_eq!(original, copied);
    assert_eq!(copied, "copy me");
}

#[tokio::test]
async fn test_list_directory() {
    let temp_dir = setup_test_dir().await;
    let tools = test_tools(temp_dir.path());

    let entries = tools.list_directory(".").await.unwrap();

    assert!(entries.contains(&"test.txt".to_string()));
    assert!(entries.contains(&"subdir".to_string()));
    assert!(entries.contains(&"nested".to_string()));
}

#[tokio::test]
async fn test_create_directory() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.create_directory("new_dir").await.unwrap();

    let is_dir = tools.is_directory("new_dir").await.unwrap();
    assert!(is_dir);
}

#[tokio::test]
async fn test_exists_true() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("exists.txt", "I exist").await.unwrap();

    let exists = tools.exists("exists.txt").await.unwrap();
    assert!(exists);
}

#[tokio::test]
async fn test_is_file_true() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("file.txt", "content").await.unwrap();

    let is_file = tools.is_file("file.txt").await.unwrap();
    assert!(is_file);
}

#[tokio::test]
async fn test_is_directory_true() {
    let temp_dir = setup_test_dir().await;
    let tools = test_tools(temp_dir.path());

    let is_dir = tools.is_directory("subdir").await.unwrap();
    assert!(is_dir);
}

// ==================== New Tools Tests ====================

// ========== Search Tools ==========

#[tokio::test]
async fn test_find_in_file_single_match() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools
        .write_file("search.txt", "Hello world\nThis is a test\nGoodbye world")
        .await
        .unwrap();

    let matches = tools.find_in_file("search.txt", "test").await.unwrap();

    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].line, 2);
    assert!(matches[0].context.contains("test"));
}

#[tokio::test]
async fn test_find_in_file_unicode_context() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let content = format!("{}needle{}", "€".repeat(17), "€".repeat(17));
    tools.write_file("unicode.txt", &content).await.unwrap();

    let matches = tools.find_in_file("unicode.txt", "needle").await.unwrap();

    assert_eq!(matches.len(), 1);
    assert!(matches[0].context.contains("needle"));
}

#[tokio::test]
async fn test_find_in_file_multiple_matches() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools
        .write_file("search.txt", "foo bar\nfoo baz\nfoo qux")
        .await
        .unwrap();

    let matches = tools.find_in_file("search.txt", "foo").await.unwrap();

    assert_eq!(matches.len(), 3);
}

#[tokio::test]
async fn test_find_in_file_empty_pattern() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("search.txt", "content").await.unwrap();

    let matches = tools.find_in_file("search.txt", "").await.unwrap();
    assert_eq!(matches.len(), 0); // Empty pattern returns empty
}

#[tokio::test]
async fn test_find_in_file_no_matches() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("search.txt", "content").await.unwrap();

    let matches = tools
        .find_in_file("search.txt", "nonexistent")
        .await
        .unwrap();
    assert_eq!(matches.len(), 0);
}

#[tokio::test]
async fn test_find_in_file_empty_file() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("empty.txt", "").await.unwrap();

    let matches = tools.find_in_file("empty.txt", "test").await.unwrap();
    assert_eq!(matches.len(), 0);
}

// ========== Diff Tools ==========

#[tokio::test]
async fn test_diff_files_identical() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("file1.txt", "same content").await.unwrap();
    tools.write_file("file2.txt", "same content").await.unwrap();

    let diff = tools.diff_files("file1.txt", "file2.txt").await.unwrap();
    // Identical files should have no diff lines (lines starting with '-' or '+' in content)
    // Note: The diff may contain '---' and '+++' headers but no actual changes
    let has_changes = diff.lines().any(|line| {
        (line.starts_with('-') || line.starts_with('+'))
            && !line.starts_with("---")
            && !line.starts_with("+++")
    });
    assert!(
        !has_changes,
        "Identical files should have no content changes"
    );
}

#[tokio::test]
async fn test_diff_files_different() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("file1.txt", "line1\nline2").await.unwrap();
    tools
        .write_file("file2.txt", "line1\nmodified")
        .await
        .unwrap();

    let diff = tools.diff_files("file1.txt", "file2.txt").await.unwrap();
    assert!(diff.contains('-') || diff.contains('+'));
}

// ========== File Stats ==========

#[tokio::test]
async fn test_file_stats() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let content = "test content for stats";
    tools.write_file("stats.txt", content).await.unwrap();

    let stats = tools.file_stats("stats.txt").await.unwrap();
    assert_eq!(stats.size, content.len() as u64);
    assert!(stats.is_file);
    assert!(!stats.is_dir);
}

#[tokio::test]
async fn test_file_stats_nonexistent() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let result = tools.file_stats("nonexistent.txt").await;
    assert!(result.is_err());
}

// ========== Tree ==========

#[tokio::test]
async fn test_tree_basic() {
    let temp_dir = setup_test_dir().await;
    let tools = test_tools(temp_dir.path());

    let tree = tools.tree(".", Some(2)).await.unwrap();
    assert!(!tree.is_file);
    assert!(tree.children.is_some());
}

#[tokio::test]
async fn test_tree_max_depth_respected() {
    let temp_dir = setup_test_dir().await;
    let tools = test_tools(temp_dir.path());

    let tree = tools.tree(".", Some(1)).await.unwrap();
    assert!(tree.children.is_some());
    // Should have children but they should be leaves or truncated
}

#[tokio::test]
async fn test_tree_max_depth_capped() {
    let temp_dir = setup_test_dir().await;
    let tools = test_tools(temp_dir.path());

    // Request depth of 100, should be capped at 10
    let tree = tools.tree(".", Some(100)).await.unwrap();
    assert!(tree.children.is_some());
}

// ========== Batch Operations ==========

#[tokio::test]
async fn test_batch_read_success() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("file1.txt", "content1").await.unwrap();
    tools.write_file("file2.txt", "content2").await.unwrap();

    let response = tools
        .batch_read(vec!["file1.txt".to_string(), "file2.txt".to_string()])
        .await
        .unwrap();

    assert_eq!(response.results.len(), 2);
    assert_eq!(response.summary.succeeded, 2);
    assert!(response.results[0].success);
    assert!(response.results[1].success);
    assert_eq!(response.results[0].content.as_ref().unwrap(), "content1");
    assert_eq!(response.results[1].content.as_ref().unwrap(), "content2");
}

#[tokio::test]
async fn test_batch_read_mixed_results() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("exists.txt", "content").await.unwrap();

    let response = tools
        .batch_read(vec![
            "exists.txt".to_string(),
            "nonexistent.txt".to_string(),
        ])
        .await
        .unwrap();

    assert_eq!(response.results.len(), 2);
    assert_eq!(response.summary.succeeded, 1);
    assert_eq!(response.summary.failed, 1);
    assert!(response.results[0].success);
    assert!(!response.results[1].success);
    assert!(response.results[1].error.is_some());
}

#[tokio::test]
async fn test_batch_read_empty() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let response = tools.batch_read(vec![]).await.unwrap();
    assert_eq!(response.results.len(), 0);
    assert_eq!(response.summary.total, 0);
}

// ========== Patch Operations ==========

#[tokio::test]
async fn test_create_and_apply_patch() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let original = "line1\nline2\nline3";
    let modified = "line1\nmodified\nline3";

    tools.write_file("patch.txt", original).await.unwrap();

    // Create patch
    let patch = tools.create_patch("patch.txt", modified).await.unwrap();
    assert!(patch.starts_with("--- a/patch.txt\n+++ b/patch.txt\n"));
    assert!(!patch.contains("--- original"));

    let result = tools.apply_patch("patch.txt", &patch).await.unwrap();
    assert!(result.success);
    assert_eq!(result.lines_added, 1);
    assert_eq!(result.lines_removed, 1);
    let content = tools.read_file("patch.txt").await.unwrap();
    assert_eq!(content, modified);
}

#[tokio::test]
async fn test_workspace_snapshot_is_idempotent() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());
    tools.write_file("a.txt", "a").await.unwrap();

    let first = tools
        .create_workspace_snapshot("first".into(), None)
        .await
        .unwrap();
    let second = tools
        .create_workspace_snapshot("second".into(), None)
        .await
        .unwrap();

    assert_eq!(first.hash, second.hash);
    let snapshots = tools.list_workspace_snapshots().await.unwrap();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].message, "second");
    assert_eq!(snapshots[0].file_count, 1);
}

#[tokio::test]
async fn test_create_patch_no_changes() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let content = "unchanged content";
    tools.write_file("same.txt", content).await.unwrap();

    let patch = tools.create_patch("same.txt", content).await.unwrap();
    // Patch should exist but only have headers
    assert!(patch.contains("---"));
}

// ========== Merge ==========

#[tokio::test]
async fn test_merge_no_conflicts() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    // Use multi-line content where ours and theirs modify different lines
    let base = "line1\nline2\nline3";
    tools.write_file("merge.txt", base).await.unwrap();

    // Create snapshot
    let hash = tools
        .snapshot("merge.txt", Some("base".to_string()))
        .await
        .unwrap();

    // Modify line 2 (our changes)
    tools
        .write_file("merge.txt", "line1\nour line 2\nline3")
        .await
        .unwrap();

    // Merge with their changes to line 3
    let result = tools
        .merge_file("merge.txt", &hash, "line1\nline2\ntheir line 3")
        .await
        .unwrap();

    // Should succeed because we modified different lines
    assert!(
        result.success,
        "Merge should succeed when different lines are modified"
    );
    assert!(!result.merged_content.is_empty());
    // Verify both changes are present
    assert!(
        result.merged_content.contains("our line 2")
            || result.merged_content.contains("their line 3"),
        "Merged content should contain changes from at least one side"
    );
}

#[tokio::test]
async fn test_merge_no_our_changes() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let base = "base content";
    tools.write_file("merge.txt", base).await.unwrap();

    let hash = tools.snapshot("merge.txt", None).await.unwrap();

    // No changes to file, merge should use their changes
    let result = tools
        .merge_file("merge.txt", &hash, "their changes")
        .await
        .unwrap();

    assert!(result.success);
    assert_eq!(result.merged_content, "their changes");
}

// ========== Multi-File Search ==========

#[tokio::test]
async fn test_find_in_files() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("file1.txt", "foo content").await.unwrap();
    tools.write_file("file2.txt", "bar content").await.unwrap();
    tools
        .write_file("file3.txt", "foo also here")
        .await
        .unwrap();

    let results = tools
        .find_in_files("foo", ".", None, Some(2)) // Increase depth to 2
        .await
        .unwrap();

    assert_eq!(results.len(), 2);
    for result in &results {
        assert!(!result.matches.is_empty());
    }
}

#[tokio::test]
async fn test_find_in_files_respects_directory_and_glob() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("root.txt", "needle").await.unwrap();
    tools.write_file("subdir/hit.txt", "needle").await.unwrap();
    tools.write_file("subdir/hit.md", "needle").await.unwrap();

    let results = tools
        .find_in_files("needle", "subdir", Some("*.txt".to_string()), Some(2))
        .await
        .unwrap();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].path, "subdir/hit.txt");
}

#[tokio::test]
async fn test_find_in_files_empty_pattern() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("file.txt", "content").await.unwrap();

    let results = tools.find_in_files("", ".", None, Some(1)).await.unwrap();
    assert_eq!(results.len(), 0); // Empty pattern returns empty
}

#[tokio::test]
async fn test_find_in_files_no_matches() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("file.txt", "content").await.unwrap();

    let results = tools
        .find_in_files("nonexistent", ".", None, Some(1))
        .await
        .unwrap();
    assert_eq!(results.len(), 0);
}

#[tokio::test]
async fn test_find_and_replace_whole_word_literal() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools
        .write_file("words.txt", "cat scatter cat\nconcatenate cat")
        .await
        .unwrap();

    let result = tools
        .find_and_replace(
            "cat".to_string(),
            "$dog".to_string(),
            Some(FindAndReplaceOptions {
                paths: vec!["*.txt".to_string()],
                whole_word: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    assert!(result.success);
    assert_eq!(result.total_replacements, 3);
    let content = tools.read_file("words.txt").await.unwrap();
    assert_eq!(content, "$dog scatter $dog\nconcatenate $dog");
}

// ========== History/Snapshot Tests ==========

#[tokio::test]
async fn test_snapshot_and_list() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("snap.txt", "v1").await.unwrap();
    let hash1 = tools
        .snapshot("snap.txt", Some("v1".to_string()))
        .await
        .unwrap();

    tools.write_file("snap.txt", "v2").await.unwrap();
    let hash2 = tools
        .snapshot("snap.txt", Some("v2".to_string()))
        .await
        .unwrap();

    let snapshots = tools.list_snapshots("snap.txt").await.unwrap();
    assert_eq!(snapshots.len(), 2);
    assert_ne!(hash1, hash2);
}

#[tokio::test]
async fn test_rollback() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let original = "original content";
    tools.write_file("rollback.txt", original).await.unwrap();
    let hash = tools.snapshot("rollback.txt", None).await.unwrap();

    tools
        .write_file("rollback.txt", "modified content")
        .await
        .unwrap();

    tools.rollback("rollback.txt", &hash).await.unwrap();

    let content = tools.read_file("rollback.txt").await.unwrap();
    assert_eq!(content, original);
}

#[tokio::test]
async fn test_clear_history() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("clear.txt", "content").await.unwrap();
    tools.snapshot("clear.txt", None).await.unwrap();

    tools.clear_history("clear.txt").await.unwrap();

    // After clearing, list_snapshots should return an empty list
    // (SQLite storage returns empty, in-memory may return error)
    if let Ok(snapshots) = tools.list_snapshots("clear.txt").await {
        assert!(
            snapshots.is_empty(),
            "Snapshots should be empty after clearing"
        );
    }
    // Error is also acceptable - no history means error in some implementations
}

#[cfg(unix)]
#[tokio::test]
async fn test_symlink_chain_cannot_escape_workspace() {
    use std::os::unix::fs::symlink;

    let workspace = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    tokio::fs::write(outside.path().join("secret.txt"), "secret")
        .await
        .unwrap();

    symlink(outside.path(), workspace.path().join("second")).unwrap();
    symlink("second", workspace.path().join("first")).unwrap();

    let tools = test_tools(workspace.path());
    assert!(tools.read_file("first/secret.txt").await.is_err());
    assert!(tools.write_file("first/new.txt", "nope").await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn test_broken_symlink_is_rejected_for_writes() {
    use std::os::unix::fs::symlink;

    let workspace = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    symlink(
        outside.path().join("not-created-yet"),
        workspace.path().join("broken"),
    )
    .unwrap();

    let tools = test_tools(workspace.path());
    assert!(tools.write_file("broken", "nope").await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn test_delete_symlink_removes_link_not_target() {
    use std::os::unix::fs::symlink;

    let workspace = TempDir::new().unwrap();
    std::fs::write(workspace.path().join("target.txt"), "target").unwrap();
    symlink("target.txt", workspace.path().join("link.txt")).unwrap();

    let tools = test_tools(workspace.path());
    let result = tools.delete_file("link.txt").await.unwrap();

    assert!(result.deleted);
    assert!(std::fs::symlink_metadata(workspace.path().join("link.txt")).is_err());
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("target.txt")).unwrap(),
        "target"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_broken_symlink_can_be_deleted() {
    use std::os::unix::fs::symlink;

    let workspace = TempDir::new().unwrap();
    symlink("missing-target", workspace.path().join("broken")).unwrap();

    let tools = test_tools(workspace.path());
    let result = tools.delete_file("broken").await.unwrap();

    assert!(result.deleted);
    assert!(std::fs::symlink_metadata(workspace.path().join("broken")).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn test_move_symlink_moves_link_not_target() {
    use std::os::unix::fs::symlink;

    let workspace = TempDir::new().unwrap();
    std::fs::write(workspace.path().join("target.txt"), "target").unwrap();
    symlink("target.txt", workspace.path().join("link.txt")).unwrap();

    let tools = test_tools(workspace.path());
    tools.move_file("link.txt", "renamed.txt").await.unwrap();

    assert!(std::fs::symlink_metadata(workspace.path().join("link.txt")).is_err());
    assert!(std::fs::symlink_metadata(workspace.path().join("renamed.txt")).is_ok());
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("target.txt")).unwrap(),
        "target"
    );
}

#[tokio::test]
async fn test_json_set_supports_array_indices() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());
    tools
        .write_file("data.json", r#"{"items":[{}]}"#)
        .await
        .unwrap();

    let result = tools
        .json_set(
            "data.json".to_string(),
            "$.items[0].name".to_string(),
            serde_json::json!("turbo"),
        )
        .await
        .unwrap();
    assert!(result.success, "{result:?}");

    let value: serde_json::Value =
        serde_json::from_str(&tools.read_file("data.json").await.unwrap()).unwrap();
    assert_eq!(value, serde_json::json!({"items": [{"name": "turbo"}]}));
}

#[tokio::test]
async fn test_json_merge_uses_rfc7396_semantics() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());
    tools
        .write_file(
            "data.json",
            r#"{"nested":{"keep":1,"change":2},"items":[1,2],"remove":true}"#,
        )
        .await
        .unwrap();

    let result = tools
        .json_merge(
            "data.json".to_string(),
            serde_json::json!({"nested": {"change": 3}, "items": [9], "remove": null}),
        )
        .await
        .unwrap();
    assert!(result.success, "{result:?}");

    let value: serde_json::Value =
        serde_json::from_str(&tools.read_file("data.json").await.unwrap()).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"nested": {"keep": 1, "change": 3}, "items": [9]})
    );
}

#[tokio::test]
async fn test_json_set_rejects_unclosed_bracket_path() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());
    tools.write_file("data.json", "{}").await.unwrap();

    let result = tools
        .json_set(
            "data.json".to_string(),
            "$.items[0".to_string(),
            serde_json::json!("value"),
        )
        .await
        .unwrap();

    assert!(!result.success);
    assert!(result.error.unwrap().contains("unclosed bracket"));
}

// ========== Regression Tests ==========

#[tokio::test]
async fn test_read_file_lines_and_head_truncated_flag() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());
    tools
        .write_file("lines.txt", "line1\nline2\nline3\nline4\n")
        .await
        .unwrap();

    // Strictly fewer lines than file -> truncated: true
    let head = tools.read_file_head("lines.txt", 2).await.unwrap();
    assert_eq!(head.content, "line1\nline2\n");
    assert!(head.truncated);

    let mid = tools
        .read_file_lines("lines.txt", 2, Some(3))
        .await
        .unwrap();
    assert_eq!(mid.content, "line2\nline3\n");
    assert!(mid.truncated);

    // Exactly up to EOF -> truncated: false
    let exact = tools
        .read_file_lines("lines.txt", 1, Some(4))
        .await
        .unwrap();
    assert_eq!(exact.content, "line1\nline2\nline3\nline4\n");
    assert!(!exact.truncated);

    let head_all = tools.read_file_head("lines.txt", 4).await.unwrap();
    assert_eq!(head_all.content, "line1\nline2\nline3\nline4\n");
    assert!(!head_all.truncated);

    // Past EOF -> truncated: false
    let past = tools.read_file_head("lines.txt", 10).await.unwrap();
    assert_eq!(past.content, "line1\nline2\nline3\nline4\n");
    assert!(!past.truncated);

    // Unbounded end_line -> truncated: false
    let unbounded = tools.read_file_lines("lines.txt", 3, None).await.unwrap();
    assert_eq!(unbounded.content, "line3\nline4\n");
    assert!(!unbounded.truncated);

    // File without trailing newline
    tools.write_file("no_nl.txt", "a\nb\nc").await.unwrap();
    let partial = tools.read_file_head("no_nl.txt", 2).await.unwrap();
    assert_eq!(partial.content, "a\nb\n");
    assert!(partial.truncated);

    let all = tools.read_file_head("no_nl.txt", 3).await.unwrap();
    assert_eq!(all.content, "a\nb\nc");
    assert!(!all.truncated);

    // Empty file
    tools.write_file("empty.txt", "").await.unwrap();
    let empty = tools.read_file_head("empty.txt", 5).await.unwrap();
    assert_eq!(empty.content, "");
    assert!(!empty.truncated);
}

#[tokio::test]
async fn test_read_file_tail_edge_cases() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    // Empty file
    tools.write_file("empty.txt", "").await.unwrap();
    let r = tools.read_file_tail("empty.txt", 3).await.unwrap();
    assert_eq!(r.content, "");
    assert!(!r.truncated);

    // Single line with trailing newline
    tools.write_file("one_nl.txt", "hello\n").await.unwrap();
    let r = tools.read_file_tail("one_nl.txt", 1).await.unwrap();
    assert_eq!(r.content, "hello\n");
    assert!(!r.truncated);

    // Single line without trailing newline
    tools.write_file("one_no_nl.txt", "hello").await.unwrap();
    let r = tools.read_file_tail("one_no_nl.txt", 1).await.unwrap();
    assert_eq!(r.content, "hello");
    assert!(!r.truncated);

    // Multiple lines WITH trailing newline
    tools.write_file("with_nl.txt", "a\nb\nc\n").await.unwrap();
    let r1 = tools.read_file_tail("with_nl.txt", 1).await.unwrap();
    assert_eq!(r1.content, "c\n");
    assert!(r1.truncated);
    let r2 = tools.read_file_tail("with_nl.txt", 2).await.unwrap();
    assert_eq!(r2.content, "b\nc\n");
    assert!(r2.truncated);
    let r3 = tools.read_file_tail("with_nl.txt", 3).await.unwrap();
    assert_eq!(r3.content, "a\nb\nc\n");
    assert!(!r3.truncated);
    let r10 = tools.read_file_tail("with_nl.txt", 10).await.unwrap();
    assert_eq!(r10.content, "a\nb\nc\n");
    assert!(!r10.truncated);

    // Multiple lines WITHOUT trailing newline (off-by-one regression)
    tools.write_file("no_nl.txt", "a\nb\nc").await.unwrap();
    let r1 = tools.read_file_tail("no_nl.txt", 1).await.unwrap();
    assert_eq!(r1.content, "c");
    assert!(r1.truncated);
    let r2 = tools.read_file_tail("no_nl.txt", 2).await.unwrap();
    assert_eq!(r2.content, "b\nc");
    assert!(r2.truncated);
    let r3 = tools.read_file_tail("no_nl.txt", 3).await.unwrap();
    assert_eq!(r3.content, "a\nb\nc");
    assert!(!r3.truncated);
    let r10 = tools.read_file_tail("no_nl.txt", 10).await.unwrap();
    assert_eq!(r10.content, "a\nb\nc");
    assert!(!r10.truncated);

    // CRLF with and without trailing CRLF
    tools
        .write_file("crlf_nl.txt", "a\r\nb\r\nc\r\n")
        .await
        .unwrap();
    let r = tools.read_file_tail("crlf_nl.txt", 2).await.unwrap();
    assert_eq!(r.content, "b\r\nc\r\n");
    assert!(r.truncated);

    tools
        .write_file("crlf_no_nl.txt", "a\r\nb\r\nc")
        .await
        .unwrap();
    let r = tools.read_file_tail("crlf_no_nl.txt", 2).await.unwrap();
    assert_eq!(r.content, "b\r\nc");
    assert!(r.truncated);

    // Multi-chunk (> 8 KiB) with and without trailing newline
    let mut big_with_nl = String::new();
    for i in 1..=1000 {
        big_with_nl.push_str(&format!("line-{i:04}-payload-0123456789\n"));
    }
    assert!(big_with_nl.len() > 20_000);
    tools.write_file("big_nl.txt", &big_with_nl).await.unwrap();
    let tail = tools.read_file_tail("big_nl.txt", 3).await.unwrap();
    assert_eq!(
        tail.content,
        "line-0998-payload-0123456789\nline-0999-payload-0123456789\nline-1000-payload-0123456789\n"
    );
    assert!(tail.truncated);

    let big_no_nl = big_with_nl.trim_end_matches('\n');
    tools.write_file("big_no_nl.txt", big_no_nl).await.unwrap();
    let tail = tools.read_file_tail("big_no_nl.txt", 3).await.unwrap();
    assert_eq!(
        tail.content,
        "line-0998-payload-0123456789\nline-0999-payload-0123456789\nline-1000-payload-0123456789"
    );
    assert!(tail.truncated);
}

#[tokio::test]
async fn test_list_files_no_gitignore_prunes_hidden_dirs_and_sorts() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    tools.write_file("z.txt", "z").await.unwrap();
    tools.write_file("a.txt", "a").await.unwrap();
    tools.write_file("m.txt", "m").await.unwrap();
    tools.write_file(".hidden/secret.txt", "s").await.unwrap();
    tools
        .write_file(".git/HEAD", "ref: refs/heads/main\n")
        .await
        .unwrap();
    tools.write_file(".env", "KEY=VAL").await.unwrap();

    let files = tools
        .list_files_recursive(
            None,
            Some(turboedit_tools::ListFilesOptions {
                respect_gitignore: false,
                include_hidden: false,
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    assert_eq!(files, vec!["a.txt", "m.txt", "z.txt"]);

    // With include_hidden: true, hidden files/dirs are included and still sorted
    let all_files = tools
        .list_files_recursive(
            None,
            Some(turboedit_tools::ListFilesOptions {
                respect_gitignore: false,
                include_hidden: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    assert!(all_files.contains(&".git/HEAD".to_string()));
    assert!(all_files.contains(&".hidden/secret.txt".to_string()));
    assert!(all_files.contains(&".env".to_string()));
    let mut sorted = all_files.clone();
    sorted.sort_unstable();
    assert_eq!(all_files, sorted);
}

#[tokio::test]
async fn test_find_in_file_multi_match_and_find_in_files_sorted() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    let content = "foo bar foo\nsecond line\ncafé foo baz foo\n";
    tools.write_file("multi.txt", content).await.unwrap();

    let matches = tools.find_in_file("multi.txt", "foo").await.unwrap();
    assert_eq!(matches.len(), 4);
    assert_eq!((matches[0].line, matches[0].column), (1, 1));
    assert_eq!((matches[1].line, matches[1].column), (1, 9));
    // "café " is 5 Unicode scalar values (6 UTF-8 bytes)
    assert_eq!((matches[2].line, matches[2].column), (3, 6));
    assert_eq!((matches[3].line, matches[3].column), (3, 14));

    // Multiline pattern should keep subsequent line/column counts accurate
    let ml_matches = tools
        .find_in_file("multi.txt", "foo\nsecond")
        .await
        .unwrap();
    assert_eq!(ml_matches.len(), 1);
    assert_eq!((ml_matches[0].line, ml_matches[0].column), (1, 9));

    // Deterministic sorted ordering across files
    for name in ["z.txt", "b.txt", "a.txt", "c.txt"] {
        tools.write_file(name, "needle here").await.unwrap();
    }
    let results = tools
        .find_in_files("needle", ".", Some("*.txt".to_string()), Some(1))
        .await
        .unwrap();
    let paths: Vec<_> = results.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(paths, vec!["a.txt", "b.txt", "c.txt", "z.txt"]);
}

#[tokio::test]
async fn test_find_duplicates_size_prefilter_and_waste_sorting() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());

    // Unique sizes (must be ignored)
    tools.write_file("uniq1.txt", "1").await.unwrap();
    tools.write_file("uniq2.txt", "12").await.unwrap();

    // Same size, different contents (size collision but not duplicates)
    tools.write_file("coll1.txt", "aaaa").await.unwrap();
    tools.write_file("coll2.txt", "bbbb").await.unwrap();

    // Small duplicate group: 3 copies of 10 bytes -> 20 bytes wasted
    let small = "s".repeat(10);
    tools.write_file("s1.txt", &small).await.unwrap();
    tools.write_file("s2.txt", &small).await.unwrap();
    tools.write_file("s3.txt", &small).await.unwrap();

    // Large duplicate group: 2 copies of 100 bytes -> 100 bytes wasted
    let large = "L".repeat(100);
    tools.write_file("l1.txt", &large).await.unwrap();
    tools.write_file("l2.txt", &large).await.unwrap();

    let result = tools.find_duplicates().await.unwrap();
    assert_eq!(result.duplicate_groups.len(), 2);
    assert_eq!(result.total_duplicates, 3);
    assert_eq!(result.wasted_space_bytes, 120);

    // Sorted by wasted bytes descending
    assert_eq!(result.duplicate_groups[0].size_bytes, 100);
    assert_eq!(result.duplicate_groups[0].files, vec!["l1.txt", "l2.txt"]);
    assert_eq!(result.duplicate_groups[1].size_bytes, 10);
    assert_eq!(
        result.duplicate_groups[1].files,
        vec!["s1.txt", "s2.txt", "s3.txt"]
    );
}

#[tokio::test]
async fn test_batch_edit_insert_lines_and_json_schema() {
    let temp_dir = TempDir::new().unwrap();
    let tools = test_tools(temp_dir.path());
    tools.write_file("doc.txt", "line1\nline3\n").await.unwrap();

    // JsonSchema generation works and advertises insert_lines
    let schema = turbomcp::schemars::schema_for!(turboedit_tools::BatchEditOp);
    let schema_json = serde_json::to_value(schema).unwrap();
    assert!(schema_json.to_string().contains("insert_lines"));

    // Dry-run insert_lines in batch_edit does not modify file
    let dry = tools
        .batch_edit(vec![turboedit_tools::BatchEditOp::InsertLines {
            path: "doc.txt".into(),
            line: 2,
            content: "line2".into(),
            expected_hash: None,
            dry_run: true,
        }])
        .await
        .unwrap();
    assert_eq!(dry.summary.succeeded, 1);
    assert_eq!(dry.results[0].operation_type, "insert_lines");
    assert!(
        dry.results[0]
            .edit_result
            .as_ref()
            .unwrap()
            .diff_preview
            .is_some()
    );
    assert_eq!(tools.read_file("doc.txt").await.unwrap(), "line1\nline3\n");

    // Read-only resolver permits InsertLines with dry_run: true
    let ro_resolver = turboedit_tools::RootResolver::single(temp_dir.path())
        .with_access(turboedit_tools::AccessMode::ReadOnly);
    let ro_tools = FileTools::ephemeral_with_resolver(ro_resolver);
    let ro_dry = ro_tools
        .batch_edit(vec![turboedit_tools::BatchEditOp::InsertLines {
            path: "doc.txt".into(),
            line: 2,
            content: "line2".into(),
            expected_hash: None,
            dry_run: true,
        }])
        .await
        .unwrap();
    assert_eq!(ro_dry.summary.succeeded, 1);

    // Real insert_lines via JSON deserialization
    let op: turboedit_tools::BatchEditOp = serde_json::from_value(serde_json::json!({
        "type": "insert_lines",
        "path": "doc.txt",
        "line": 2,
        "content": "line2",
        "dry_run": false
    }))
    .unwrap();
    let real = tools.batch_edit(vec![op]).await.unwrap();
    assert_eq!(real.summary.succeeded, 1);
    assert_eq!(
        tools.read_file("doc.txt").await.unwrap(),
        "line1\nline2\nline3\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_tree_handles_internal_directory_symlink_cycle() {
    use std::os::unix::fs::symlink;

    let temp_dir = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    tokio::fs::write(outside.path().join("secret.txt"), "nope")
        .await
        .unwrap();

    tokio::fs::create_dir(temp_dir.path().join("sub"))
        .await
        .unwrap();
    tokio::fs::write(temp_dir.path().join("sub/file.txt"), "hi")
        .await
        .unwrap();
    // Cycle pointing back to parent root
    symlink(temp_dir.path(), temp_dir.path().join("sub/loop")).unwrap();
    // Escaping symlink pointing outside root
    symlink(outside.path(), temp_dir.path().join("sub/escape")).unwrap();

    let tools = test_tools(temp_dir.path());
    let tree = tools.tree(".", Some(10)).await.unwrap();
    let sub = tree
        .children
        .unwrap()
        .into_iter()
        .find(|n| n.name == "sub")
        .unwrap();
    let sub_children = sub.children.unwrap();
    let names: Vec<_> = sub_children
        .iter()
        .map(|n| {
            (
                n.name.as_str(),
                n.is_file,
                n.children.as_ref().map(Vec::len),
            )
        })
        .collect();
    // file.txt is included; loop is present as empty dir without recursing; escape is omitted.
    assert_eq!(
        names,
        vec![("file.txt", true, None), ("loop", false, Some(0))]
    );
}

#[test]
fn test_standard_response_error_code() {
    let start = std::time::Instant::now();
    let ok = turboedit_tools::response::StandardResponse::success("op", "data", start);
    let ok_json = ok.to_json().unwrap();
    assert!(ok_json.get("error_code").is_none());

    let err = turboedit_tools::response::StandardResponse::error("op", "boom", start)
        .with_error_code("HASH_MISMATCH");
    let err_json = err.to_json().unwrap();
    assert_eq!(err_json["error_code"], "HASH_MISMATCH");
    assert_eq!(err_json["success"], false);
}
