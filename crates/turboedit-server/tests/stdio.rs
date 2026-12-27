//! Reproduce local-model calls through the real MCP transport and generated schemas.
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};

struct Client {
    stdin: ChildStdin,
    replies: Lines<BufReader<ChildStdout>>,
    id: usize,
}

impl Client {
    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let mut request = json!({"jsonrpc":"2.0", "method":method, "params":params});
        let notify = method.starts_with("notifications/");
        if !notify {
            request["id"] = self.id.into();
        }
        self.stdin
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        if notify {
            return Value::Null;
        }
        loop {
            let line = self
                .replies
                .next_line()
                .await
                .unwrap()
                .expect("server exited");
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply.get("id").is_none() {
                continue;
            }
            assert_eq!(reply["id"], self.id, "{reply}");
            assert!(reply.get("result").is_some(), "{reply}");
            return reply["result"].clone();
        }
    }

    async fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let result = self
            .request(
                "tools/call",
                json!({
                    "name":format!("turboedit__{tool}"), "arguments":arguments
                }),
            )
            .await;
        assert_eq!(
            result["structuredContent"]["success"], true,
            "{tool}: {result}"
        );
        result["structuredContent"]["data"].clone()
    }
}

#[tokio::test]
async fn legacy_workflow_over_stdio() {
    workflow(true).await;
}

#[tokio::test]
async fn grouped_workflow_over_stdio() {
    workflow(false).await;
}

async fn workflow(legacy: bool) {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_turboedit"))
        .env("TURBOEDIT_CONFIG_DIR", state.path())
        .arg("--working-dir")
        .arg(dir.path())
        .arg("serve")
        .args(legacy.then_some("--legacy-tools"))
        .env_remove("TURBOEDIT_DEFAULT_ROOT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut client = Client {
        stdin: child.stdin.take().unwrap(),
        replies: BufReader::new(child.stdout.take().unwrap()).lines(),
        id: 0,
    };
    tokio::time::timeout(Duration::from_secs(30), async move {
        client
            .request(
                "initialize",
                json!({
                    "protocolVersion":"2025-11-25", "capabilities":{},
                    "clientInfo":{"name":"regression","version":"1"}
                }),
            )
            .await;
        client.request("notifications/initialized", json!({})).await;
        let listed = client.request("tools/list",json!({})).await;
        let tools = listed["tools"].as_array().unwrap();
        assert_eq!(tools.len(), if legacy {65} else {19});
        for tool in tools {
            let ann = tool["annotations"].as_object().unwrap_or_else(|| {
                panic!("missing annotations on {}", tool["name"])
            });
            for key in ["readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"] {
                assert!(
                    ann.get(key).and_then(Value::as_bool).is_some(),
                    "missing boolean {key} on {}",
                    tool["name"]
                );
            }
        }
        let find_ann = |name: &str| {
            tools
                .iter()
                .find(|t| t["name"] == name)
                .unwrap_or_else(|| panic!("missing tool {name}"))["annotations"]
                .clone()
        };
        let exec_ann = find_ann("turboedit__exec");
        assert_eq!(exec_ann["readOnlyHint"], false);
        assert_eq!(exec_ann["destructiveHint"], true);
        assert_eq!(exec_ann["openWorldHint"], true);
        if legacy {
            let read_ann = find_ann("turboedit__read_file");
            assert_eq!(read_ann["readOnlyHint"], true);
            assert_eq!(read_ann["destructiveHint"], false);
            assert_eq!(read_ann["openWorldHint"], false);
            let write_ann = find_ann("turboedit__write_file");
            assert_eq!(write_ann["readOnlyHint"], false);
            assert_eq!(write_ann["destructiveHint"], true);
            assert_eq!(write_ann["idempotentHint"], true);
            assert_eq!(write_ann["openWorldHint"], false);
            let mkdir_ann = find_ann("turboedit__create_directory");
            assert_eq!(mkdir_ann["readOnlyHint"], false);
            assert_eq!(mkdir_ann["destructiveHint"], false);
            assert_eq!(mkdir_ann["idempotentHint"], true);
        } else {
            for name in [
                "turboedit__read",
                "turboedit__find",
                "turboedit__diff",
                "turboedit__git_read",
                "turboedit__workspace",
                "turboedit__system",
            ] {
                let ann = find_ann(name);
                assert_eq!(ann["readOnlyHint"], true, "{name}");
                assert_eq!(ann["destructiveHint"], false, "{name}");
                assert_eq!(ann["openWorldHint"], false, "{name}");
            }
            for name in [
                "turboedit__write",
                "turboedit__edit",
                "turboedit__bulk",
                "turboedit__git_write",
            ] {
                let ann = find_ann(name);
                assert_eq!(ann["readOnlyHint"], false, "{name}");
                assert_eq!(ann["destructiveHint"], true, "{name}");
                assert_eq!(ann["openWorldHint"], false, "{name}");
            }
        }
        if !legacy {
            let path = "test.json";
            client.call("write",json!({"command":"file","path":path,"content":"{}"})).await;
            let saved = client.call("snapshot",json!({"command":"create","path":path})).await;
            let merged = client.call("json",json!({"command":"merge","path":path,"updates":{"more":2}})).await;
            let diff = client.call("diff",json!({"command":"versions","path":path,"hash1":saved["hash"],"hash2":merged["new_hash"]})).await;
            assert!(diff["diff"].as_str().unwrap().contains("more"));
            client.call("batch",json!({"command":"read","paths":[path]})).await;
            let found = client.call("find",json!({"command":"files","pattern":"*.json","options":{"min_size_bytes":2,"limit":1}})).await;
            assert_eq!(found["files"],json!([path]));
            client.call("bulk",json!({"command":"delete","pattern":"*.json","dry_run":true})).await;
            for args in [
                json!({"path":path}),
                json!({"command":"unknown","path":path}),
                json!({"command":"set","path":path,"json_path":"$.more"}),
                json!({"command":"get","path":path,"json_path":"$.more","updates":{}}),
            ] {
                let reply = client.request("tools/call", json!({"name":"turboedit__json","arguments":args})).await;
                assert_eq!(reply["isError"],true,"{reply}");
            }
            assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(dir.path().join(path)).unwrap()).unwrap(), json!({"more":2}));
            drop(client);
            assert!(child.wait().await.unwrap().success());
            return;
        }
        let path = "test.json";
        client
            .call("write_file", json!({"path":path,"content":"{\"ok\":1}"}))
            .await;
        let saved = client.call("snapshot", json!({"path":path})).await;
        let merged = client
            .call("json_merge", json!({"path":path,"updates":"{\"more\":2}"}))
            .await;
        assert_eq!(saved["hash"], merged["old_hash"]);
        let diff = client
            .call(
                "diff_versions",
                json!({
                    "path":path,"hash1":saved["hash"],"hash2":merged["new_hash"]
                }),
            )
            .await;
        assert!(diff["diff"].as_str().unwrap().contains("more"));
        client
            .call(
                "bulk_delete",
                json!({"root":".","pattern":"*.json","dry_run":true}),
            )
            .await;
        let plan = client
            .call(
                "bulk_move",
                json!({
                    "root":dir.path(),"pattern":"*.json","destination":"out",
                    "dry_run":false, "options":"{\"dry_run\":true}"
                }),
            )
            .await;
        assert_eq!(plan["files_processed"], 1);
        client.call("find_and_replace", json!({
            "root":"workspace","pattern":"ok","replacement":"changed","options":{"dry_run":true}
        })).await;
        let file = dir.path().join(path);
        assert_eq!(
            serde_json::from_slice::<Value>(&std::fs::read(&file).unwrap()).unwrap(),
            json!({"ok":1,"more":2})
        );
        client
            .call("rollback", json!({"path":path, "hash":saved["hash"]}))
            .await;
        assert_eq!(std::fs::read_to_string(file).unwrap(), "{\"ok\":1}");
        drop(client);
        assert!(child.wait().await.unwrap().success());
    })
    .await
    .expect("stdio workflow timed out");
}

#[test]
fn strict_policy_denies_exec_and_conflicting_flags() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let invoke = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_turboedit"))
            .env("TURBOEDIT_CONFIG_DIR", state.path())
            .env_remove("TURBOEDIT_AUTO_APPROVE")
            .env_remove("TURBOEDIT_DEFAULT_ROOT")
            .arg("--working-dir")
            .arg(dir.path())
            .arg("--strict-policy")
            .args(args)
            .output()
            .unwrap()
    };
    let result = invoke(&["exec", "go", "version"]);
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Permission denied"));
    assert_eq!(
        invoke(&["--auto-approve", "get-policy"]).status.code(),
        Some(2)
    );
    let result = invoke(&["get-policy"]);
    assert!(result.status.success());
    let policy: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(policy["data"]["policy"]["default"], "deny");
    assert_eq!(policy["data"]["policy"]["allowlist"], json!([]));
}

#[tokio::test]
async fn read_only_profile_rejects_mutations_over_stdio() {
    let project = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let file = project.path().join("data.json");
    std::fs::write(&file, "{}").unwrap();
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_turboedit"));
        cmd.current_dir(project.path())
            .env("TURBOEDIT_CONFIG_DIR", config.path())
            .env_remove("TURBOEDIT_AUTO_APPROVE")
            .env_remove("TURBOEDIT_ALLOW_RUNTIME_ROOTS")
            .env_remove("TURBOEDIT_DEFAULT_ROOT")
            .env_remove("TURBOEDIT_WORKING_DIR")
            .env_remove("TURBOEDIT_ISOLATION");
        cmd
    };
    let created = command()
        .args(["profile", "create", "docs"])
        .output()
        .await
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    for legacy in [false, true] {
        let mut child = command()
            .args(["serve", "--profile", "docs"])
            .args(legacy.then_some("--legacy-tools"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut client = Client {
            stdin: child.stdin.take().unwrap(),
            replies: BufReader::new(child.stdout.take().unwrap()).lines(),
            id: 0,
        };
        tokio::time::timeout(Duration::from_secs(15), async move {
            client
                .request(
                    "initialize",
                    json!({
                        "protocolVersion":"2025-11-25","capabilities":{"elicitation":{"form":{}}},
                        "clientInfo":{"name":"regression","version":"1"}
                    }),
                )
                .await;
            client.request("notifications/initialized", json!({})).await;

            let path = "data.json";
            if !legacy {
                let data = client
                    .call("read", json!({"command":"file","path":path}))
                    .await;
                assert_eq!(data["content"], "{}");
                client
                    .call(
                        "write",
                        json!({"command":"file","path":path,"content":"new","dry_run":true}),
                    )
                    .await;
                let health = client.call("system", json!({"command":"health"})).await;
                assert_eq!(health["policy"]["access"], "read-only");
                assert_eq!(health["snapshot_store"]["type"], "disabled");
                let info = client.call("workspace", json!({"command":"cwd"})).await;
                assert_eq!(info["can_write"], false);
            }
            for (group, action, tool, mut args) in [
                (
                    "write",
                    "file",
                    "write_file",
                    json!({"path":path,"content":"new"}),
                ),
                (
                    "write",
                    "insert",
                    "insert_lines",
                    json!({"path":path,"line":1,"content":"new"}),
                ),
                (
                    "edit",
                    "file",
                    "edit_file",
                    json!({"path":path,"edits":"invalid"}),
                ),
                (
                    "edit",
                    "replace",
                    "find_and_replace",
                    json!({"pattern":"{}","replacement":"new"}),
                ),
                (
                    "json",
                    "merge",
                    "json_merge",
                    json!({"path":path,"updates":{"a":1}}),
                ),
                (
                    "json",
                    "set",
                    "json_set",
                    json!({"path":path,"json_path":"$.a","value":1}),
                ),
                (
                    "batch",
                    "edit",
                    "batch_edit",
                    json!({"operations":[{"type":"delete","path":path}]}),
                ),
                ("file", "delete", "delete_file", json!({"path":path})),
                (
                    "file",
                    "move",
                    "move_file",
                    json!({"from":path,"to":"other"}),
                ),
                (
                    "file",
                    "copy",
                    "copy_file",
                    json!({"from":path,"to":"other"}),
                ),
                (
                    "directory",
                    "create",
                    "create_directory",
                    json!({"path":"other"}),
                ),
                (
                    "patch",
                    "apply",
                    "apply_patch",
                    json!({"path":path,"patch":""}),
                ),
                (
                    "patch",
                    "merge",
                    "merge_file",
                    json!({"path":path,"base_hash":"abc","their_content":"new"}),
                ),
                (
                    "bulk",
                    "move",
                    "bulk_move",
                    json!({"pattern":"*.json","destination":"other"}),
                ),
                ("bulk", "delete", "bulk_delete", json!({"pattern":"*.json"})),
                ("snapshot", "create", "snapshot", json!({"path":path})),
                (
                    "snapshot",
                    "restore",
                    "rollback",
                    json!({"path":path,"hash":"abc"}),
                ),
                ("snapshot", "clear", "clear_history", json!({"path":path})),
                (
                    "snapshot",
                    "workspace_create",
                    "create_workspace_snapshot",
                    json!({"message":"test"}),
                ),
                (
                    "snapshot",
                    "workspace_restore",
                    "restore_workspace_snapshot",
                    json!({"workspace_hash":"abc"}),
                ),
                ("git_write", "add", "git_add", json!({"paths":[path]})),
                ("git_read", "diff", "git_diff", json!({})),
                ("exec", "", "exec", json!({"command":"echo","argv":[]})),
            ] {
                let name = if legacy || action.is_empty() {
                    tool
                } else {
                    args["command"] = action.into();
                    group
                };
                let result = client
                    .request(
                        "tools/call",
                        json!({
                            "name":format!("turboedit__{name}"),"arguments":args
                        }),
                    )
                    .await;
                assert_eq!(result["isError"], true, "{tool}: {result}");
                assert!(
                    result.to_string().contains("Permission denied"),
                    "{tool}: {result}"
                );
            }
            let result = client
                .request(
                    "tools/call",
                    json!({"name":"turboedit__add_root","arguments":{"name":"more"}}),
                )
                .await;
            assert!(result.to_string().contains("disabled"), "{result}");
            drop(client);
            assert!(child.wait().await.unwrap().success());
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{}");
        assert_eq!(std::fs::read_dir(project.path()).unwrap().count(), 1);
    }
}

#[tokio::test]
async fn json_log_format_writes_valid_json_to_stderr_and_keeps_stdout_clean() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_turboedit"))
        .env("TURBOEDIT_CONFIG_DIR", state.path())
        .env_remove("TURBOEDIT_DEFAULT_ROOT")
        .env_remove("RUST_LOG")
        .arg("--working-dir")
        .arg(dir.path())
        .args(["--log-level", "info", "--log-format", "json", "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut client = Client {
        stdin: child.stdin.take().unwrap(),
        replies: BufReader::new(child.stdout.take().unwrap()).lines(),
        id: 0,
    };
    let stderr = child.stderr.take().unwrap();
    let stderr_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut collected = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            collected.push(line);
        }
        collected
    });
    tokio::time::timeout(Duration::from_secs(15), async move {
        client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "json-logs", "version": "1"}
                }),
            )
            .await;
        client.request("notifications/initialized", json!({})).await;
        let listed = client.request("tools/list", json!({})).await;
        assert_eq!(listed["tools"].as_array().unwrap().len(), 19);
        drop(client);
        assert!(child.wait().await.unwrap().success());
    })
    .await
    .expect("json log stdio run timed out");

    let stderr_lines = stderr_task.await.unwrap();
    let non_empty: Vec<_> = stderr_lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    assert!(!non_empty.is_empty(), "expected JSON log lines on stderr");
    for line in non_empty {
        let parsed: Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("stderr line is not valid JSON: {e}: {line}"));
        assert!(parsed.get("level").is_some(), "missing level in {line}");
        assert!(parsed.get("fields").is_some(), "missing fields in {line}");
    }
}
