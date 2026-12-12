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
