//! Exercise operator commands in isolated config and project directories.
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn cli(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_turboedit"));
    cmd.current_dir(dir)
        .env("TURBOEDIT_CONFIG_DIR", dir.join("config"))
        .env_remove("TURBOEDIT_AUTO_APPROVE")
        .env_remove("TURBOEDIT_ALLOW_RUNTIME_ROOTS")
        .env_remove("TURBOEDIT_DEFAULT_ROOT")
        .env_remove("TURBOEDIT_WORKING_DIR")
        .env_remove("TURBOEDIT_ISOLATION");
    cmd
}

fn run(dir: &Path, args: &[&str]) -> Output {
    cli(dir).args(args).output().unwrap()
}

fn success(dir: &Path, args: &[&str]) -> Value {
    let result = run(dir, args);
    assert!(result.status.success(), "{args:?}: {result:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}

#[test]
fn saved_projects_and_stdio_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for project in ["api", "docs folder"] {
        fs::create_dir(dir.join(project)).unwrap();
    }
    success(dir, &["profile", "create", "docs", "docs folder"]);
    success(
        dir,
        &["profile", "create", "api", "api", "--access", "read-write"],
    );
    let list = success(dir, &["profile", "list"]);
    assert_eq!(list[0]["name"], "api");
    assert_eq!(list[1]["access"], "read-only");
    assert_eq!(
        list[1]["path"],
        json!(dir.join("docs folder").canonicalize().unwrap())
    );
    assert_eq!(success(dir, &["profile", "show", "docs"]), list[1]);
    let config = success(dir, &["mcp", "config", "docs", "api"]);
    let docs = &config["mcpServers"]["turboedit-docs"];
    assert_eq!(
        docs["args"],
        json!(["serve", "--transport", "stdio", "--profile", "docs"])
    );
    assert_eq!(
        docs["env"]["TURBOEDIT_CONFIG_DIR"],
        json!(dir.join("config"))
    );
    assert!(Path::new(docs["command"].as_str().unwrap()).is_absolute());
    assert!(config["mcpServers"]["turboedit-api"].is_object());
    let codex = run(dir, &["mcp", "config", "docs", "api", "--client", "codex"]);
    let text = String::from_utf8(codex.stdout).unwrap();
    assert!(text.contains("[mcp_servers.turboedit-docs]"));
    assert!(text.contains("[mcp_servers.turboedit-api]"));
    assert!(text.contains(&format!("args = {}", docs["args"])));

    let vscode = success(dir, &["mcp", "config", "docs", "api", "--client", "vscode"]);
    assert!(vscode.get("mcpServers").is_none());
    let vscode_docs = &vscode["servers"]["turboedit-docs"];
    assert_eq!(vscode_docs["type"], "stdio");
    assert_eq!(vscode_docs["command"], docs["command"]);
    assert_eq!(vscode_docs["args"], docs["args"]);
    assert_eq!(
        vscode_docs["env"]["TURBOEDIT_CONFIG_DIR"],
        json!(dir.join("config"))
    );
    assert_eq!(vscode["servers"]["turboedit-api"]["type"], "stdio");

    let claude = cli(dir)
        .env("TURBOEDIT_CONFIG_DIR", dir.join("config dir"))
        .args(["profile", "create", "spaced", "docs folder"])
        .output()
        .unwrap();
    assert!(claude.status.success(), "{claude:?}");
    let claude_out = cli(dir)
        .env("TURBOEDIT_CONFIG_DIR", dir.join("config dir"))
        .args(["mcp", "config", "spaced", "--client", "claude-code"])
        .output()
        .unwrap();
    assert!(claude_out.status.success(), "{claude_out:?}");
    let claude_text = String::from_utf8(claude_out.stdout).unwrap();
    let line = claude_text.trim();
    assert!(line.starts_with("claude mcp add --transport stdio turboedit-spaced "));
    let expected_env = format!(
        "'TURBOEDIT_CONFIG_DIR={}'",
        dir.join("config dir").display()
    );
    assert!(
        line.contains(&expected_env),
        "expected quoted env {expected_env} in {line}"
    );
    assert!(line.contains(" -- "));
    assert!(line.ends_with("serve --transport stdio --profile spaced"));
    assert!(!dir.join("api/.turboedit").exists());

    success(
        dir,
        &["--profile", "api", "write", "file", "--content", "ok"],
    );
    assert_eq!(fs::read_to_string(dir.join("api/file")).unwrap(), "ok");
    assert!(
        !run(dir, &["--profile", "api", "exec", "echo", "ok"])
            .status
            .success()
    );
    assert!(
        !run(
            dir,
            &["--profile", "docs", "write", "file", "--content", "bad"]
        )
        .status
        .success()
    );
    assert!(!dir.join("docs folder/file").exists());
    assert!(!dir.join("docs folder/.turboedit").exists());
    fs::write(dir.join("api/disposable.txt"), "remove").unwrap();
    success(dir, &["--profile", "api", "bulk-delete", "*.txt"]);
    assert!(!dir.join("api/disposable.txt").exists());
    success(dir, &["profile", "set-access", "api", "read-only"]);
    assert!(
        !run(dir, &["--profile", "api", "delete", "file"])
            .status
            .success()
    );
    success(dir, &["profile", "set-access", "api", "allow-all"]);
    let policy = success(dir, &["--profile", "api", "get-policy"]);
    assert_eq!(policy["data"]["policy"]["auto_approve"], true);
    let result = success(
        dir,
        &[
            "--profile",
            "api",
            "exec",
            "--",
            env!("CARGO_BIN_EXE_turboedit"),
            "--version",
        ],
    );
    assert_eq!(result["data"]["exit_code"], 0);
    assert!(
        !run(
            dir,
            &[
                "--profile",
                "api",
                "read",
                "../config/profiles/config/api.json"
            ]
        )
        .status
        .success()
    );
    success(dir, &["profile", "remove", "api"]);
    assert!(dir.join("api/file").exists());
    assert!(!run(dir, &["--profile", "api", "health"]).status.success());
}

#[test]
fn invalid_profiles_and_overrides_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("project")).unwrap();
    success(dir, &["profile", "create", "docs", "project"]);
    for args in [
        &["profile", "create", "../escape", "project"][..],
        &["profile", "create", "Upper", "project"],
        &[
            "profile",
            "create",
            "docs",
            "project",
            "--access",
            "allow-all",
        ],
        &["profile", "create", "unsafe", ".", "--access", "read-write"],
        &["profile", "create", "missing", "missing"],
        &[
            "profile",
            "create",
            "typo",
            "project",
            "--access",
            "readwrite",
        ],
        &["--profile", "docs", "health", "--auto-approve"],
        &["--profile", "docs", "serve", "--allow-runtime-roots"],
        &["--profile", "docs", "serve", "--isolation", "docker"],
        &["--profile", "docs", "get-policy", "--access", "allow-all"],
        &["--profile", "docs", "cwd", "--root", "more=."],
        &["--profile", "docs", "--working-dir", ".", "health"],
        &["--access", "read-only", "health", "--auto-approve"],
    ] {
        assert!(!run(dir, args).status.success(), "{args:?}");
    }
    let result = cli(dir)
        .env("TURBOEDIT_AUTO_APPROVE", "true")
        .args(["--profile", "docs", "health"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert_eq!(
        success(dir, &["profile", "show", "docs"])["access"],
        "read-only"
    );
    fs::write(dir.join("config/profiles/config/docs.json"), "{invalid").unwrap();
    assert!(!run(dir, &["--profile", "docs", "health"]).status.success());
    assert!(!dir.join(".turboedit").exists());
    assert!(!dir.join("project/.turboedit").exists());
}

#[test]
fn one_off_access_applies_to_all_named_roots() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("first")).unwrap();
    fs::create_dir(dir.join("second")).unwrap();
    fs::write(dir.join("second/file"), "ok").unwrap();
    let invoke = |args: &[&str]| {
        cli(dir)
            .args([
                "--root",
                "one=first",
                "--root",
                "two=second",
                "--access",
                "read-only",
            ])
            .args(args)
            .output()
            .unwrap()
    };
    assert!(invoke(&["read", "@two/file"]).status.success());
    assert!(!invoke(&["move", "@two/file", "@one/file"]).status.success());
    assert!(
        invoke(&["write", "@two/file", "--content", "preview", "--dry-run"])
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(dir.join("second/file")).unwrap(), "ok");
    assert!(!dir.join("first/.turboedit").exists());
}

#[cfg(unix)]
#[test]
fn profile_rejects_a_redirected_directory() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let project = dir.join("project");
    let replacement = dir.join("replacement");
    fs::create_dir(&project).unwrap();
    success(
        dir,
        &[
            "profile",
            "create",
            "docs",
            "project",
            "--access",
            "read-write",
        ],
    );
    fs::rename(&project, &replacement).unwrap();
    std::os::unix::fs::symlink(&replacement, &project).unwrap();
    let result = run(dir, &["--profile", "docs", "health"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("changed since creation"));
    assert!(!replacement.join(".turboedit").exists());
}

#[test]
fn central_storage_is_shared_by_directory_and_isolated_by_root_set() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for project in ["one", "two"] {
        fs::create_dir(dir.join(project)).unwrap();
        fs::write(dir.join(project).join("file"), project).unwrap();
    }
    success(
        dir,
        &[
            "profile",
            "create",
            "first",
            "one",
            "--access",
            "read-write",
        ],
    );
    assert!(dir.join("config/profiles/config/first.json").is_file());
    assert!(!dir.join("config/profiles/db").exists());
    success(dir, &["--profile", "first", "snapshot", "file"]);
    let store = |args: &[&str]| {
        let result = success(dir, args);
        Path::new(result["data"]["snapshot_store"]["path"].as_str().unwrap()).to_owned()
    };
    let db = store(&["--profile", "first", "health"]);
    assert!(db.starts_with(dir.join("config/profiles/db")));
    assert!(db.is_file());
    assert_eq!(db, store(&["--working-dir", "one", "health"]));
    assert_ne!(db, store(&["--working-dir", "two", "health"]));
    assert_ne!(
        db,
        store(&["--working-dir", "one", "--root", "other=two", "health"])
    );
    success(dir, &["profile", "remove", "first"]);
    fs::write(dir.join("one/file"), "changed").unwrap();
    let history = success(dir, &["--working-dir", "one", "snapshots", "file"]);
    assert_eq!(history["data"]["snapshots"].as_array().unwrap().len(), 1);
    assert!(!dir.join("one/.turboedit").exists());
    assert!(!dir.join("two/.turboedit").exists());
    assert_eq!(
        success(dir, &["cleanup", "--apply", "--older-than-days", "0"])["count"],
        0
    );
    assert!(db.is_file());
}

#[test]
fn cleanup_previews_and_removes_only_stale_managed_files() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    let result = success(dir, &["--working-dir", "project", "health"]);
    let db = Path::new(result["data"]["snapshot_store"]["path"].as_str().unwrap());
    let store = db.parent().unwrap();
    let preview = ["cleanup", "--older-than-days", "0"];
    let apply = ["cleanup", "--older-than-days", "0", "--apply"];
    assert_eq!(success(dir, &apply)["count"], 0);
    fs::rename(project, dir.join("moved")).unwrap();
    assert_eq!(success(dir, &["cleanup", "--apply"])["count"], 0);
    fs::write(store.join("unmanaged"), "preserve").unwrap();
    assert_eq!(success(dir, &apply)["count"], 0);
    fs::remove_file(store.join("unmanaged")).unwrap();
    let marker = store.join("roots.json");
    let metadata = fs::read(&marker).unwrap();
    fs::write(&marker, "[]").unwrap();
    assert_eq!(success(dir, &apply)["count"], 0);
    fs::write(&marker, metadata).unwrap();
    #[cfg(unix)]
    {
        let link = store.join("snapshots.db-wal");
        std::os::unix::fs::symlink(&marker, &link).unwrap();
        assert_eq!(success(dir, &apply)["count"], 0);
        fs::remove_file(link).unwrap();
    }
    for file in [
        "snapshots.db-wal",
        "snapshots.db-shm",
        "snapshots.db-journal",
    ] {
        fs::write(store.join(file), "old").unwrap();
    }
    let plan = success(dir, &preview);
    assert_eq!(plan["count"], 1);
    assert_eq!(plan["dry_run"], true);
    assert!(plan["bytes"].as_u64().unwrap() > 0);
    assert!(db.exists());
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(31 * 86_400);
    for file in fs::read_dir(store).unwrap() {
        fs::File::options()
            .write(true)
            .open(file.unwrap().path())
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    assert_eq!(
        success(dir, &["cleanup", "--older-than-days", "60"])["count"],
        0
    );
    assert_eq!(success(dir, &["cleanup"])["count"], 1);
    assert_eq!(success(dir, &["cleanup", "--apply"])["count"], 1);
    assert!(!store.exists());
    assert_eq!(success(dir, &apply)["count"], 0);
}

#[test]
fn cleanup_skips_an_open_database_even_after_the_project_moves() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("project")).unwrap();
    let result = success(dir, &["--working-dir", "project", "health"]);
    let db = Path::new(result["data"]["snapshot_store"]["path"].as_str().unwrap());
    let tools = turboedit_tools::FileTools::with_config(
        dir.join("project"),
        turboedit_tools::FileToolsConfig {
            snapshot_dir: Some(dir.join("config/profiles")),
            ..Default::default()
        },
    );
    assert!(
        matches!(tools.snapshot_store_status(), turboedit_tools::SnapshotStoreStatus::Persistent(path) if path == db)
    );
    fs::rename(dir.join("project"), dir.join("moved")).unwrap();
    let args = ["cleanup", "--older-than-days", "0", "--apply"];
    assert_eq!(success(dir, &args)["count"], 0);
    assert!(db.exists());
    drop(tools);
    assert_eq!(success(dir, &args)["count"], 1);
}

#[cfg(unix)]
#[test]
fn default_paths_and_read_only_sessions() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("project")).unwrap();
    let invoke = |args: &[&str]| {
        let result = cli(dir)
            .env_remove("TURBOEDIT_CONFIG_DIR")
            .env("HOME", dir)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    };
    invoke(&["cleanup"]);
    invoke(&[
        "--access",
        "read-only",
        "--working-dir",
        "project",
        "health",
    ]);
    assert!(!dir.join(".turboedit").exists());
    invoke(&["profile", "create", "review", "project"]);
    invoke(&["--profile", "review", "health"]);
    assert!(dir.join(".turboedit/profiles/config/review.json").is_file());
    assert!(!dir.join(".turboedit/profiles/db").exists());
    invoke(&["--working-dir", "project", "health"]);
    assert!(dir.join(".turboedit/profiles/db").is_dir());
}

#[test]
fn cli_parity_subcommands_end_to_end() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    let extra = dir.join("extra");
    fs::create_dir(&extra).unwrap();

    fs::write(project.join("alpha.txt"), "hello world\nfoo bar\n").unwrap();
    fs::write(project.join("keep.rs"), "fn main() {}\n").unwrap();
    fs::write(project.join("skip.rs"), "fn skip() {}\n").unwrap();
    fs::write(project.join("big.log"), "x".repeat(200)).unwrap();
    fs::write(extra.join("note.txt"), "foobar foo\n").unwrap();

    // roots & list-tools annotations
    let roots = cli(dir)
        .args([
            "--working-dir",
            project.to_str().unwrap(),
            "--root",
            &format!("extra={}", extra.display()),
            "roots",
        ])
        .output()
        .unwrap();
    assert!(roots.status.success(), "{roots:?}");
    let roots_json: Value = serde_json::from_slice(&roots.stdout).unwrap();
    assert_eq!(roots_json["roots"].as_array().unwrap().len(), 2);

    let listed = success(
        dir,
        &["--working-dir", project.to_str().unwrap(), "list-tools"],
    );
    let tools = listed["tools"].as_array().unwrap();
    assert!(!tools.is_empty());
    assert!(tools.iter().all(|t| t["annotations"].is_object()));

    // read-range
    let range = success(
        dir,
        &[
            "--working-dir",
            project.to_str().unwrap(),
            "read-range",
            "alpha.txt",
            "--start",
            "6",
            "--end",
            "11",
        ],
    );
    assert_eq!(range["data"]["content"], "world");

    // list-files with --exclude, --file-type, --min-size, --max-size, --offset, --limit, --root
    let filtered = success(
        dir,
        &[
            "--working-dir",
            project.to_str().unwrap(),
            "--root",
            &format!("extra={}", extra.display()),
            "list-files",
            "--file-type",
            "rs",
            "--exclude",
            "skip.rs",
            "--min-size",
            "1",
            "--max-size",
            "100",
            "--offset",
            "0",
            "--limit",
            "5",
            "--in-root",
            "workspace",
        ],
    );
    assert_eq!(filtered["data"]["files"], json!(["keep.rs"]));

    let extra_files = success(
        dir,
        &[
            "--working-dir",
            project.to_str().unwrap(),
            "--root",
            &format!("extra={}", extra.display()),
            "list-files",
            "--in-root",
            "extra",
        ],
    );
    assert_eq!(extra_files["data"]["files"], json!(["@extra/note.txt"]));

    // replace with --whole-word, --path, --in-root
    let replaced = success(
        dir,
        &[
            "--working-dir",
            project.to_str().unwrap(),
            "--root",
            &format!("extra={}", extra.display()),
            "replace",
            "foo",
            "baz",
            "--whole-word",
            "--path",
            "*.txt",
            "--in-root",
            "extra",
        ],
    );
    assert_eq!(replaced["data"]["total_replacements"], 1);
    assert_eq!(
        fs::read_to_string(extra.join("note.txt")).unwrap(),
        "foobar baz\n"
    );

    // snapshot -> write -> diff-versions -> merge -> clear-history
    let base = success(
        dir,
        &[
            "--working-dir",
            project.to_str().unwrap(),
            "snapshot",
            "alpha.txt",
        ],
    );
    let base_hash = base["data"]["hash"].as_str().unwrap();
    let updated = success(
        dir,
        &[
            "--working-dir",
            project.to_str().unwrap(),
            "write",
            "alpha.txt",
            "--content",
            "hello rust\nfoo bar\n",
        ],
    );
    let updated_hash = updated["data"]["hash"].as_str().unwrap();
    let diff = success(
        dir,
        &[
            "--working-dir",
            project.to_str().unwrap(),
            "diff-versions",
            "alpha.txt",
            base_hash,
            updated_hash,
        ],
    );
    assert!(diff["data"]["diff"].as_str().unwrap().contains("rust"));

    let merged = success(
        dir,
        &[
            "--working-dir",
            project.to_str().unwrap(),
            "merge",
            "alpha.txt",
            "--base-hash",
            base_hash,
            "--content",
            "hello world\nfoo baz\n",
        ],
    );
    assert_eq!(merged["success"], true);
    assert_eq!(
        fs::read_to_string(project.join("alpha.txt")).unwrap(),
        "hello rust\nfoo baz\n"
    );

    let cleared = success(
        dir,
        &[
            "--working-dir",
            project.to_str().unwrap(),
            "clear-history",
            "alpha.txt",
        ],
    );
    assert_eq!(cleared["data"]["cleared"], true);

    // patch create & patch apply
    let patch_resp = success(
        dir,
        &[
            "--working-dir",
            project.to_str().unwrap(),
            "patch",
            "create",
            "keep.rs",
            "--content",
            "fn main() {\n    println!(\"hi\");\n}\n",
        ],
    );
    let patch_text = patch_resp["data"]["patch"].as_str().unwrap();
    let patch_file = dir.join("keep.patch");
    fs::write(&patch_file, patch_text).unwrap();
    let applied = success(
        dir,
        &[
            "--working-dir",
            project.to_str().unwrap(),
            "patch",
            "apply",
            "keep.rs",
            "--patch-file",
            patch_file.to_str().unwrap(),
        ],
    );
    assert_eq!(applied["success"], true);
    assert!(
        fs::read_to_string(project.join("keep.rs"))
            .unwrap()
            .contains("println!(\"hi\")")
    );
}
