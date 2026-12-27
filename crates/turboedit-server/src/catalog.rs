//! Project the generated MCP handlers into command families. Keep the original
//! handlers as the single source of argument types, policy checks and results.
use crate::TurboEditServer;
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, sync::Arc};
use turbomcp::{MethodRouter, prelude::*};

struct Family {
    name: &'static str,
    commands: &'static [(&'static str, &'static str)],
}

macro_rules! family {
    ($name:ident, $($command:ident => $handler:ident),+ $(,)?) => {
        Family {
            name: concat!("turboedit__", stringify!($name)),
            commands: &[$((stringify!($command), concat!("turboedit__", stringify!($handler)))),+],
        }
    };
}

const FAMILIES: &[Family] = &[
    family!(read, file => read_file, lines => read_lines, range => read_range, head => head, tail => tail),
    family!(write, file => write_file, insert => insert_lines),
    family!(edit, file => edit_file, replace => find_and_replace),
    family!(batch, read => batch_read, edit => batch_edit),
    family!(file, stats => file_stats, exists => exists, is_file => is_file, is_directory => is_directory,
        move => move_file, copy => copy_file, delete => delete_file),
    family!(directory, list => list_directory, tree => tree, create => create_directory),
    family!(find, files => list_files_recursive, in_file => find_in_file, in_files => find_in_files, large => find_large_files,
        duplicates => find_duplicates, semantic => semantic_search),
    family!(diff, files => diff_files, versions => diff_versions),
    family!(patch, create => create_patch, apply => apply_patch, merge => merge_file),
    family!(json, get => json_get, set => json_set, merge => json_merge),
    family!(bulk, move => bulk_move, delete => bulk_delete),
    family!(snapshot, create => snapshot, list => list_snapshots, restore => rollback, clear => clear_history,
        workspace_create => create_workspace_snapshot, workspace_list => list_workspace_snapshots,
        workspace_restore => restore_workspace_snapshot),
    family!(git_read, status => git_status, diff => git_diff, log => git_log, show => git_show,
        branches => git_branch_list, blame => git_blame),
    family!(git_write, add => git_add, commit => git_commit, checkout => git_checkout, reset => git_reset,
        branch_create => git_branch_create, branch_delete => git_branch_delete, stash => git_stash),
    family!(workspace, roots => list_roots, cwd => get_working_directory),
    family!(system, environment => env_info, policy => get_policy, health => health_check),
];

type Index = BTreeMap<String, Arc<neutral::Tool>>;

/// Recursively flatten `anyOf` unions (ignoring wrapper `description` text so
/// `Option<ToolOptions<T>>` merges cleanly into a flat deduplicated union).
fn flatten_any_of(schema: Value) -> Vec<Value> {
    match schema {
        Value::Object(mut map)
            if matches!(map.get("anyOf"), Some(Value::Array(_)))
                && map.keys().all(|k| k == "anyOf" || k == "description") =>
        {
            let Some(Value::Array(items)) = map.remove("anyOf") else {
                unreachable!()
            };
            items.into_iter().flat_map(flatten_any_of).collect()
        }
        other => vec![other],
    }
}

fn push_unique_branches(out: &mut Vec<Value>, schema: Value) {
    for candidate in flatten_any_of(schema) {
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
}

impl Family {
    fn definition(&self, tools: &mut Index) -> McpResult<neutral::Tool> {
        let mut properties = Map::new();
        let mut defs = Map::new();
        let mut variants = Vec::new();
        let mut descriptions = Vec::new();
        let commands: Vec<_> = self.commands.iter().map(|&(cmd, _)| cmd).collect();
        properties.insert("command".into(), json!({"type":"string","enum":commands}));
        let mut tool = neutral::Tool::new(self.name, Value::Null);
        let mut all_read_only = true;
        let mut any_destructive = false;
        let mut all_idempotent = true;
        let mut any_open_world = false;
        for &(command, name) in self.commands {
            let handler = tools
                .remove(name)
                .ok_or_else(|| McpError::internal(format!("Missing handler {name}")))?;
            tool.output_schema = handler.output_schema.clone();
            let ann = handler.annotations.as_ref();
            all_read_only &= ann.and_then(|a| a.read_only_hint).unwrap_or(false);
            any_destructive |= ann.and_then(|a| a.destructive_hint).unwrap_or(true);
            all_idempotent &= ann.and_then(|a| a.idempotent_hint).unwrap_or(false);
            any_open_world |= ann.and_then(|a| a.open_world_hint).unwrap_or(true);
            descriptions.push(format!(
                "{command} — {}",
                handler.description.as_deref().unwrap_or_default()
            ));
            let mut branch = handler.input_schema.clone();
            let schema = branch
                .as_object_mut()
                .ok_or_else(|| McpError::internal(format!("Invalid schema for {name}")))?;
            schema.remove("$schema");
            if let Some(Value::Object(local)) = schema.remove("$defs") {
                for (key, value) in local {
                    if defs.get(&key).is_some_and(|old| old != &value) {
                        return Err(McpError::internal(format!(
                            "Conflicting schema definition {key} in {}",
                            self.name
                        )));
                    }
                    defs.insert(key, value);
                }
            }
            // Named-option clients inspect top-level properties. The branch
            // still enforces the exact type, required fields and allowed keys.
            let fields = schema
                .entry("properties")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .unwrap();
            for (key, field) in fields.iter() {
                if key == "command" {
                    return Err(McpError::internal(format!("{name} already takes command")));
                }
                let shared = properties
                    .entry(key.clone())
                    .or_insert_with(|| field.clone());
                if shared != field {
                    let mut branches = Vec::new();
                    push_unique_branches(&mut branches, std::mem::take(shared));
                    push_unique_branches(&mut branches, field.clone());
                    *shared = if branches.len() == 1 {
                        branches.pop().unwrap()
                    } else {
                        json!({"anyOf": branches})
                    };
                }
            }
            fields.insert("command".into(), json!({"const":command}));
            variants.push(branch);
        }
        // Flatten any nested anyOf on single-handler properties (e.g. Option<ToolOptions<T>>).
        for schema in properties.values_mut() {
            if matches!(schema.get("anyOf"), Some(Value::Array(_))) {
                let mut branches = Vec::new();
                push_unique_branches(&mut branches, std::mem::take(schema));
                *schema = if branches.len() == 1 {
                    branches.pop().unwrap()
                } else {
                    json!({"anyOf": branches})
                };
            }
        }
        // Avoid repeating identical type constraints for every variant.
        for branch in &mut variants {
            if let Some(fields) = branch["properties"].as_object_mut() {
                for (key, constraint) in fields {
                    if properties.get(key) == Some(constraint) {
                        *constraint = Value::Bool(true);
                    }
                }
            }
        }
        tool.description = Some(descriptions.join("\n"));
        if !self.commands.is_empty() {
            tool.annotations = Some(
                neutral::ToolAnnotations::new()
                    .with_read_only(all_read_only)
                    .with_destructive(any_destructive)
                    .with_idempotent(all_idempotent)
                    .with_open_world(any_open_world),
            );
        }
        tool.input_schema = json!({"type":"object", "properties":properties, "required":["command"],
            "additionalProperties":false, "oneOf":variants});
        if !defs.is_empty() {
            tool.input_schema["$defs"] = Value::Object(defs);
        }
        Ok(tool)
    }
}

#[derive(Clone)]
pub struct Catalog {
    handlers: TurboEditServer,
    tools: Arc<Index>,
    legacy: bool,
}

impl TurboEditServer {
    pub async fn catalog(self, legacy: bool) -> McpResult<Catalog> {
        let ctx = ListToolsContext::new(RequestContext::default());
        let list = self.list_tools(&ctx, neutral::ListParams::new()).await?;
        let mut tools: Index = list
            .tools
            .into_iter()
            .map(|tool| (tool.name.clone(), Arc::new(tool)))
            .collect();
        if !legacy {
            for family in FAMILIES {
                let tool = family.definition(&mut tools)?;
                tools.insert(tool.name.clone(), Arc::new(tool));
            }
        }
        Ok(Catalog {
            handlers: self,
            tools: Arc::new(tools),
            legacy,
        })
    }
}

impl McpServerCore for Catalog {
    fn server_info(&self) -> Implementation {
        self.handlers.server_info()
    }
    fn register(&self, router: MethodRouter<Self>) -> MethodRouter<Self> {
        router.with_tools()
    }
}

impl WithTools for Catalog {
    async fn lookup_tool(
        &self,
        _: &ListToolsContext,
        name: String,
    ) -> McpResult<Option<Arc<neutral::Tool>>> {
        Ok(self.tools.get(&name).cloned())
    }

    async fn list_tools(
        &self,
        _: &ListToolsContext,
        params: neutral::ListParams,
    ) -> McpResult<neutral::ListToolsResult> {
        params.reject_unknown_cursor("tools/list")?;
        Ok(neutral::ListToolsResult::new(
            self.tools.values().map(|t| (**t).clone()).collect(),
        ))
    }

    async fn call_tool(
        &self,
        ctx: &CallToolContext,
        mut params: neutral::CallToolParams,
    ) -> McpResult<neutral::CallToolResult> {
        if !self.tools.contains_key(&params.name) {
            return Ok(neutral::CallToolResult::error(format!(
                "Unknown tool {}",
                params.name
            )));
        }
        if !self.legacy
            && let Some(family) = FAMILIES.iter().find(|f| f.name == params.name)
        {
            let command = params.arguments.remove("command");
            let Some((_, handler)) = family
                .commands
                .iter()
                .find(|(cmd, _)| command.as_ref().and_then(Value::as_str) == Some(*cmd))
            else {
                return Ok(neutral::CallToolResult::error(format!(
                    "Invalid or missing command for {}",
                    params.name
                )));
            };
            params.name = (*handler).into();
        }
        self.handlers.call_tool(ctx, params).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_handler_has_one_route_and_flat_option_names() {
        let dir = tempfile::tempdir().unwrap();
        let server = TurboEditServer::ephemeral_with_root_resolver(
            turboedit_tools::RootResolver::single(dir.path()),
        );
        let legacy = server.clone().catalog(true).await.unwrap();
        let grouped = server.catalog(false).await.unwrap();
        assert_eq!(grouped.tools.len(), 19);
        let mut remaining = (*legacy.tools).clone();
        for family in FAMILIES {
            let schema = &grouped.tools[family.name].input_schema;
            assert_eq!(schema["required"], json!(["command"]));
            let mut commands = std::collections::HashSet::new();
            for (i, &(cmd, handler)) in family.commands.iter().enumerate() {
                assert!(commands.insert(cmd));
                assert_eq!(schema["properties"]["command"]["enum"][i], cmd);
                let branch = &schema["oneOf"][i];
                assert_eq!(branch["properties"]["command"]["const"], cmd);
                let original = remaining.remove(handler).unwrap();
                assert_eq!(branch["required"], original.input_schema["required"]);
                assert_eq!(branch["additionalProperties"], false);
                for name in branch["properties"].as_object().unwrap().keys() {
                    assert!(!schema["properties"][name].is_null());
                }
            }
        }
        assert_eq!(
            remaining.keys().map(String::as_str).collect::<Vec<_>>(),
            ["turboedit__add_root", "turboedit__exec", "turboedit__which"]
        );
        assert!(!dir.path().join(".turboedit").exists());
    }

    fn has_nested_any_of(value: &Value) -> bool {
        let Some(branches) = value.get("anyOf").and_then(Value::as_array) else {
            return false;
        };
        branches
            .iter()
            .any(|branch| branch.get("anyOf").is_some() || has_nested_any_of(branch))
    }

    #[tokio::test]
    async fn family_annotations_are_aggregated_conservatively() {
        let dir = tempfile::tempdir().unwrap();
        let server = TurboEditServer::ephemeral_with_root_resolver(
            turboedit_tools::RootResolver::single(dir.path()),
        );
        let grouped = server.catalog(false).await.unwrap();

        for name in [
            "turboedit__read",
            "turboedit__find",
            "turboedit__diff",
            "turboedit__git_read",
            "turboedit__workspace",
            "turboedit__system",
        ] {
            let ann = grouped.tools[name].annotations.as_ref().expect(name);
            assert_eq!(ann.read_only_hint, Some(true), "{name}");
            assert_eq!(ann.destructive_hint, Some(false), "{name}");
            assert_eq!(ann.idempotent_hint, Some(true), "{name}");
            assert_eq!(ann.open_world_hint, Some(false), "{name}");
        }

        for name in [
            "turboedit__bulk",
            "turboedit__git_write",
            "turboedit__write",
            "turboedit__edit",
        ] {
            let ann = grouped.tools[name].annotations.as_ref().expect(name);
            assert_eq!(ann.read_only_hint, Some(false), "{name}");
            assert_eq!(ann.destructive_hint, Some(true), "{name}");
            assert_eq!(ann.open_world_hint, Some(false), "{name}");
        }
    }

    #[tokio::test]
    async fn grouped_tool_properties_have_no_nested_any_of() {
        let dir = tempfile::tempdir().unwrap();
        let server = TurboEditServer::ephemeral_with_root_resolver(
            turboedit_tools::RootResolver::single(dir.path()),
        );
        let grouped = server.catalog(false).await.unwrap();

        for family in FAMILIES {
            let props = grouped.tools[family.name].input_schema["properties"]
                .as_object()
                .unwrap();
            for (prop_name, schema) in props {
                assert!(
                    !has_nested_any_of(schema),
                    "nested anyOf in {}.{prop_name}: {schema}",
                    family.name
                );
            }
        }

        let git_write_opts =
            &grouped.tools["turboedit__git_write"].input_schema["properties"]["options"];
        let any_of = git_write_opts["anyOf"]
            .as_array()
            .expect("git_write.options should have flat anyOf");
        let mut unique = std::collections::HashSet::new();
        for branch in any_of {
            assert!(
                unique.insert(branch.to_string()),
                "duplicate anyOf branch in git_write.options: {branch}"
            );
        }
        for def_ref in [
            "#/$defs/GitCommitOptions",
            "#/$defs/GitResetOptions",
            "#/$defs/GitStashOptions",
        ] {
            assert!(
                any_of.iter().any(|b| b["$ref"] == def_ref),
                "missing {def_ref} in git_write.options.anyOf: {git_write_opts}"
            );
        }
        assert!(
            any_of.iter().any(|b| b["type"] == "string"),
            "missing string branch in git_write.options.anyOf: {git_write_opts}"
        );
    }
}
