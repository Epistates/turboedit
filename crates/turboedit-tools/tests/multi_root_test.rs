use std::path::Path;

use tempfile::TempDir;
use turboedit_tools::{
    BulkOperationOptions, FileTools, FileToolsConfig, FindAndReplaceOptions, McpTools, NamedRoot,
};

fn tools_for(first: &Path, second: &Path) -> FileTools {
    FileTools::with_roots(
        vec![
            NamedRoot::new("frontend", first),
            NamedRoot::new("backend", second),
        ],
        None,
        FileToolsConfig::default(),
    )
    .unwrap()
}

#[tokio::test]
async fn reads_and_writes_select_roots_without_collisions() {
    let frontend = TempDir::new().unwrap();
    let backend = TempDir::new().unwrap();
    std::fs::write(frontend.path().join("same.txt"), "frontend").unwrap();
    std::fs::write(backend.path().join("same.txt"), "backend").unwrap();

    let tools = tools_for(frontend.path(), backend.path());

    assert_eq!(tools.read_file("same.txt").await.unwrap(), "frontend");
    assert_eq!(
        tools.read_file("@backend/same.txt").await.unwrap(),
        "backend"
    );

    tools
        .write_file("@backend/nested/new.txt", "new")
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(backend.path().join("nested/new.txt")).unwrap(),
        "new"
    );
}

#[tokio::test]
async fn snapshots_are_scoped_to_their_root() {
    let frontend = TempDir::new().unwrap();
    let backend = TempDir::new().unwrap();
    std::fs::write(frontend.path().join("same.txt"), "frontend-v1").unwrap();
    std::fs::write(backend.path().join("same.txt"), "backend-v1").unwrap();

    let tools = tools_for(frontend.path(), backend.path());
    let frontend_hash = tools.snapshot("same.txt", None).await.unwrap();
    let backend_hash = tools.snapshot("@backend/same.txt", None).await.unwrap();
    assert_ne!(frontend_hash, backend_hash);

    tools.write_file("same.txt", "frontend-v2").await.unwrap();
    tools
        .write_file("@backend/same.txt", "backend-v2")
        .await
        .unwrap();
    tools.rollback("same.txt", &frontend_hash).await.unwrap();
    tools
        .rollback("@backend/same.txt", &backend_hash)
        .await
        .unwrap();

    assert_eq!(tools.read_file("same.txt").await.unwrap(), "frontend-v1");
    assert_eq!(
        tools.read_file("@backend/same.txt").await.unwrap(),
        "backend-v1"
    );
    assert_eq!(tools.list_snapshots("same.txt").await.unwrap().len(), 1);
    assert_eq!(
        tools
            .list_snapshots("@backend/same.txt")
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn workspace_snapshots_include_all_roots() {
    let frontend = TempDir::new().unwrap();
    let backend = TempDir::new().unwrap();
    std::fs::write(frontend.path().join("front.txt"), "front").unwrap();
    std::fs::write(backend.path().join("back.txt"), "back").unwrap();

    let tools = tools_for(frontend.path(), backend.path());
    let snapshot = tools
        .create_workspace_snapshot("all roots".to_string(), None)
        .await
        .unwrap();

    assert!(snapshot.files.contains(&"front.txt".to_string()));
    assert!(snapshot.files.contains(&"@backend/back.txt".to_string()));

    std::fs::remove_file(frontend.path().join("front.txt")).unwrap();
    std::fs::remove_file(backend.path().join("back.txt")).unwrap();
    tools
        .restore_workspace_snapshot(snapshot.hash)
        .await
        .unwrap();

    assert_eq!(tools.read_file("front.txt").await.unwrap(), "front");
    assert_eq!(tools.read_file("@backend/back.txt").await.unwrap(), "back");
}

#[tokio::test]
async fn default_root_at_prefixed_paths_round_trip_through_discovery() {
    let frontend = TempDir::new().unwrap();
    let backend = TempDir::new().unwrap();
    std::fs::create_dir(frontend.path().join("@backend")).unwrap();
    std::fs::write(frontend.path().join("@backend/secret.txt"), "frontend-v1").unwrap();
    std::fs::write(backend.path().join("secret.txt"), "backend").unwrap();

    let tools = tools_for(frontend.path(), backend.path());
    let files = tools
        .list_files_recursive_for_root(None, None, None)
        .await
        .unwrap();
    assert!(files.contains(&"@frontend/@backend/secret.txt".to_string()));
    assert!(!files.contains(&"@backend/secret.txt".to_string()));

    let hash = tools
        .snapshot("@frontend/@backend/secret.txt", None)
        .await
        .unwrap();
    tools
        .write_file("@frontend/@backend/secret.txt", "frontend-v2")
        .await
        .unwrap();
    tools
        .rollback("@frontend/@backend/secret.txt", &hash)
        .await
        .unwrap();
    assert_eq!(
        tools
            .read_file("@frontend/@backend/secret.txt")
            .await
            .unwrap(),
        "frontend-v1"
    );
    assert_eq!(
        tools.read_file("@backend/secret.txt").await.unwrap(),
        "backend"
    );

    let workspace = tools
        .create_workspace_snapshot("qualified @ paths".to_string(), None)
        .await
        .unwrap();
    assert!(
        workspace
            .files
            .contains(&"@frontend/@backend/secret.txt".to_string())
    );
    std::fs::remove_file(frontend.path().join("@backend/secret.txt")).unwrap();
    tools
        .restore_workspace_snapshot(workspace.hash)
        .await
        .unwrap();
    assert_eq!(
        tools
            .read_file("@frontend/@backend/secret.txt")
            .await
            .unwrap(),
        "frontend-v1"
    );
}

#[tokio::test]
async fn discovery_and_bulk_operations_are_root_scoped() {
    let frontend = TempDir::new().unwrap();
    let backend = TempDir::new().unwrap();
    std::fs::write(frontend.path().join("same.txt"), "frontend old").unwrap();
    std::fs::write(backend.path().join("same.txt"), "backend old").unwrap();
    std::fs::write(backend.path().join("copy.txt"), "backend old").unwrap();
    std::fs::write(backend.path().join("large.bin"), vec![b'x'; 128]).unwrap();
    std::fs::write(backend.path().join("scratch.tmp"), "temporary").unwrap();
    std::fs::write(backend.path().join("move.me"), "move").unwrap();

    let tools = tools_for(frontend.path(), backend.path());
    let replaced = tools
        .find_and_replace_for_root(
            Some("backend"),
            "old".to_string(),
            "new".to_string(),
            Some(FindAndReplaceOptions {
                paths: vec!["*.txt".to_string()],
                ..FindAndReplaceOptions::default()
            }),
        )
        .await
        .unwrap();
    assert_eq!(replaced.files_modified, 2);
    assert_eq!(
        tools.read_file("@backend/same.txt").await.unwrap(),
        "backend new"
    );
    assert_eq!(tools.read_file("same.txt").await.unwrap(), "frontend old");

    let large = tools
        .find_large_files_for_root(Some("backend"), 64)
        .await
        .unwrap();
    assert_eq!(large.len(), 1);
    assert_eq!(large[0].path, "@backend/large.bin");

    let duplicates = tools
        .find_duplicates_for_root(Some("backend"))
        .await
        .unwrap();
    assert_eq!(duplicates.total_duplicates, 1);
    assert!(
        duplicates.duplicate_groups[0]
            .files
            .iter()
            .all(|path| path.starts_with("@backend/"))
    );

    let preview = tools
        .bulk_delete_for_root(
            Some("backend"),
            "*.tmp".to_string(),
            Some(BulkOperationOptions {
                dry_run: true,
                ..BulkOperationOptions::default()
            }),
        )
        .await
        .unwrap();
    assert_eq!(preview.files_processed, 1);
    assert_eq!(preview.operations[0].source, "@backend/scratch.tmp");
    assert!(backend.path().join("scratch.tmp").exists());

    let moved = tools
        .bulk_move_for_root(
            Some("backend"),
            "*.me".to_string(),
            "archive".to_string(),
            Some(BulkOperationOptions {
                dry_run: false,
                create_snapshots: false,
                ..BulkOperationOptions::default()
            }),
        )
        .await
        .unwrap();
    assert_eq!(moved.files_succeeded, 1);
    assert_eq!(
        std::fs::read_to_string(backend.path().join("archive/move.me")).unwrap(),
        "move"
    );
    assert!(!frontend.path().join("archive/move.me").exists());
}

#[tokio::test]
async fn explicit_root_selection_is_strict_in_single_root_mode() {
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join("file.txt"), "content").unwrap();
    let tools = FileTools::ephemeral(root.path());

    let list_error = tools
        .list_files_recursive_for_root(Some("misspelled"), None, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(list_error.contains("not configured"), "{list_error}");

    let git_error = tools
        .git_status_for_root(Some("misspelled"))
        .await
        .unwrap_err()
        .to_string();
    assert!(git_error.contains("not configured"), "{git_error}");

    let mcp = McpTools::new(FileTools::ephemeral(root.path()));
    let root_error = match mcp.for_root("misspelled") {
        Ok(_) => panic!("unknown root unexpectedly selected"),
        Err(error) => error.to_string(),
    };
    assert!(root_error.contains("not configured"), "{root_error}");
}

#[test]
fn runtime_roots_are_visible_through_the_shared_resolver() {
    let frontend = TempDir::new().unwrap();
    let backend = TempDir::new().unwrap();
    let tools = tools_for(frontend.path(), backend.path());
    let added = TempDir::new().unwrap();

    tools.add_root("docs".to_string(), added.path()).unwrap();
    let roots = tools.roots();

    assert_eq!(roots.len(), 3);
    assert_eq!(roots[0].name, "frontend");
    assert!(roots.iter().any(|root| root.name == "docs"));
}

#[test]
fn runtime_root_tool_requires_operator_opt_in() {
    let frontend = TempDir::new().unwrap();
    let backend = TempDir::new().unwrap();
    let added = TempDir::new().unwrap();
    let resolver = tools_for(frontend.path(), backend.path())
        .root_resolver()
        .clone();

    let denied = McpTools::new(FileTools::with_resolver(
        resolver.clone(),
        FileToolsConfig::default(),
    ));
    let error = denied
        .add_root("docs".to_string(), added.path().display().to_string())
        .unwrap_err();
    assert!(error.to_string().contains("--allow-runtime-roots"));

    let allowed = McpTools::new(FileTools::with_resolver(
        resolver,
        FileToolsConfig {
            allow_runtime_roots: true,
            ..FileToolsConfig::default()
        },
    ));
    let root = allowed
        .add_root("docs".to_string(), added.path().display().to_string())
        .unwrap();
    assert_eq!(root.name, "docs");
    assert!(!root.is_default);
    assert!(
        allowed
            .add_root("relative".to_string(), "relative/path".to_string())
            .unwrap_err()
            .to_string()
            .contains("must be absolute")
    );
}

#[tokio::test]
async fn discovery_tools_accept_absolute_roots_and_dot() {
    let frontend = TempDir::new().unwrap();
    let backend = TempDir::new().unwrap();
    std::fs::create_dir(backend.path().join("nested")).unwrap();
    std::fs::write(frontend.path().join("front.txt"), "front").unwrap();
    std::fs::write(backend.path().join("nested/back.txt"), "backend").unwrap();

    let tools = tools_for(frontend.path(), backend.path());

    let dot_files = tools
        .list_files_recursive_for_root(Some("."), Some("*.txt".to_string()), None)
        .await
        .unwrap();
    assert_eq!(dot_files, vec!["front.txt"]);

    let backend_abs = backend.path().to_str().unwrap();
    let absolute_files = tools
        .list_files_recursive_for_root(Some(backend_abs), Some("*.txt".to_string()), None)
        .await
        .unwrap();
    assert_eq!(absolute_files, vec!["@backend/nested/back.txt"]);

    let nested_abs = backend.path().join("nested");
    let large = tools
        .find_large_files_for_root(Some(nested_abs.to_str().unwrap()), 1)
        .await
        .unwrap();
    assert_eq!(large.len(), 1);
    assert_eq!(large[0].path, "@backend/nested/back.txt");

    let duplicates = tools
        .find_duplicates_for_root(Some(backend_abs))
        .await
        .unwrap();
    assert_eq!(duplicates.total_duplicates, 0);
}

#[tokio::test]
async fn bulk_move_previews_and_applies_relative_to_selected_directory() {
    let front = TempDir::new().unwrap();
    let back = TempDir::new().unwrap();
    let tools = tools_for(front.path(), back.path());
    let nested = back.path().join("pkg");
    std::fs::create_dir(&nested).unwrap();
    for (selector, dir) in [
        (".", front.path()),
        (nested.to_str().unwrap(), nested.as_path()),
    ] {
        std::fs::write(dir.join("one.tmp"), "one").unwrap();
        for dry_run in [true, false] {
            let result = tools
                .bulk_move_for_root(
                    Some(selector),
                    "*.tmp".into(),
                    "done".into(),
                    Some(BulkOperationOptions {
                        dry_run,
                        ..Default::default()
                    }),
                )
                .await
                .unwrap();
            assert!(result.success, "{:?}", result.errors);
            assert_eq!(result.files_succeeded, 1);
            assert_eq!(dir.join("one.tmp").exists(), dry_run);
            assert_eq!(dir.join("done/one.tmp").exists(), !dry_run);
        }
    }
}

#[tokio::test]
async fn bulk_operations_preserve_collisions_and_unsnapshottable_files() {
    let dir = TempDir::new().unwrap();
    let tools = FileTools::ephemeral(dir.path());
    for name in ["a", "b"] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
        std::fs::write(dir.path().join(name).join("same.txt"), name).unwrap();
    }
    for dry_run in [true, false] {
        assert!(
            tools
                .bulk_move(
                    "**/*.txt".into(),
                    "archive".into(),
                    Some(BulkOperationOptions {
                        dry_run,
                        ..Default::default()
                    })
                )
                .await
                .is_err()
        );
    }
    assert!(!dir.path().join("archive").exists());
    assert!(
        tools
            .bulk_move("a/*.txt".into(), "b".into(), None)
            .await
            .is_err()
    );
    assert_eq!(tools.read_file("b/same.txt").await.unwrap(), "b");
    std::fs::write(dir.path().join("binary.bin"), [255]).unwrap();
    let result = tools.bulk_delete("*.bin".into(), None).await.unwrap();
    assert_eq!(result.files_failed, 1);
    assert!(!result.success);
    assert!(dir.path().join("binary.bin").exists());
}

#[tokio::test]
async fn failed_json_update_reports_failure_without_writing() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("a.json");
    std::fs::write(&path, "{}").unwrap();
    let mcp = McpTools::new(FileTools::ephemeral(dir.path()));
    let result = mcp
        .json_merge("a.json".into(), "oops".into())
        .await
        .unwrap();
    assert_eq!(result["success"], false);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "{}");
}

#[tokio::test]
async fn discovery_filters_before_paging_in_both_walkers() {
    let first = TempDir::new().unwrap();
    let second = TempDir::new().unwrap();
    let tools = tools_for(first.path(), second.path());
    for (name, data) in [
        ("a.txt", "1"),
        ("b.txt", "12"),
        ("c.txt", "12"),
        ("d.txt", "123"),
        ("e.txt", "1234"),
        ("f.rs", "12"),
    ] {
        std::fs::write(second.path().join(name), data).unwrap();
    }
    for respect_gitignore in [true, false] {
        let mut options = turboedit_tools::ListFilesOptions {
            respect_gitignore,
            file_types: Some(vec!["txt".into()]),
            min_size_bytes: Some(2),
            max_size_bytes: Some(3),
            exclude: vec!["c.*".into()],
            offset: 1,
            limit: Some(1),
            ..Default::default()
        };
        let files = tools
            .list_files_recursive_for_root(Some("backend"), None, Some(options.clone()))
            .await
            .unwrap();
        assert_eq!(files, ["@backend/d.txt"]);
        options.min_size_bytes = Some(4);
        assert!(
            tools
                .list_files_recursive_for_root(Some("backend"), None, Some(options))
                .await
                .is_err()
        );
    }
}
