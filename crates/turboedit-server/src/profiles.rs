//! Operator-owned project profiles. Clients can invoke tools, never manage profiles.
use std::{collections::BTreeSet, env, fs, io::Write, path::PathBuf};

use anyhow::{Context, Result, ensure};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use turboedit_tools::{AccessMode, NamedRoot, RootResolver, storage};

#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// Save a project directory (defaults to the current directory and read-only access).
    Create {
        name: String,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// List all saved projects and their access modes.
    List,
    /// Inspect a saved profile.
    Show { name: String },
    /// Change a profile's access on the next launch.
    SetAccess {
        name: String,
        #[arg(value_parser = parse_access, value_name = "read-only|read-write|allow-all")]
        mode: AccessMode,
    },
    /// Forget a profile without deleting project files.
    Remove { name: String },
}

#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// Print stdio entries for one or more saved profiles.
    Config {
        #[arg(required = true)]
        names: Vec<String>,
        #[arg(long, value_enum, default_value = "json")]
        client: Client,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Client {
    Json,
    Codex,
    Vscode,
    ClaudeCode,
}

pub fn parse_access(value: &str) -> Result<AccessMode, String> {
    match value {
        "read-only" => Ok(AccessMode::ReadOnly),
        "read-write" => Ok(AccessMode::ReadWrite),
        "allow-all" => Ok(AccessMode::AllowAll),
        _ => Err("expected read-only, read-write or allow-all".into()),
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    name: String,
    path: PathBuf,
    access: AccessMode,
}

fn profile_path(name: &str) -> Result<PathBuf> {
    ensure!(
        (1..=64).contains(&name.len())
            && (name.as_bytes()[0].is_ascii_lowercase() || name.as_bytes()[0].is_ascii_digit())
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_')),
        "Use 1–64 lowercase letters, digits, '-' or '_' for a profile name, starting with a letter or digit"
    );
    Ok(storage::config_dir(false)?.join(format!("{name}.json")))
}

fn load(name: &str) -> Result<Profile> {
    let path = profile_path(name)?;
    ensure!(
        !path.is_symlink(),
        "Refusing to load symlinked profile {name}"
    );
    let data = fs::read(&path)
        .with_context(|| format!("Cannot read profile {name} at {}", path.display()))?;
    let profile: Profile =
        serde_json::from_slice(&data).with_context(|| format!("Invalid profile {name}"))?;
    ensure!(
        profile.name == name && profile.path.is_absolute(),
        "Invalid name or directory in profile {name}"
    );
    Ok(profile)
}

impl Profile {
    fn resolve(&self) -> Result<RootResolver> {
        let roots = RootResolver::new(vec![NamedRoot::new("workspace", &self.path)], None)?;
        ensure!(
            roots.default_path() == self.path,
            "Profile directory changed since creation. Recreate profile {}",
            self.name
        );
        let profiles = storage::profiles_dir()?.canonicalize()?;
        ensure!(
            !profiles.starts_with(&self.path) && !self.path.starts_with(&profiles),
            "A project cannot overlap TurboEdit profile or snapshot storage"
        );
        Ok(roots.with_access(self.access))
    }

    fn save(&self, create: bool) -> Result<Value> {
        let path = profile_path(&self.name)?;
        let dir = storage::config_dir(true)?;
        self.resolve()?;
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer_pretty(&mut file, self)?;
        writeln!(file)?;
        file.as_file().sync_all()?;
        if create {
            file.persist_noclobber(path)
                .context("Cannot create profile without overwriting an existing entry")?;
        } else {
            file.persist(path)?;
        }
        Ok(serde_json::to_value(self)?)
    }
}

pub fn resolve(name: &str) -> Result<RootResolver> {
    load(name)?.resolve()
}

pub fn manage(cmd: &ProfileCommand, access: Option<AccessMode>) -> Result<Value> {
    match cmd {
        ProfileCommand::Create { name, path } => {
            let path = path
                .canonicalize()
                .with_context(|| format!("Cannot open {}", path.display()))?;
            ensure!(path.is_dir(), "Project path must be a directory");
            Profile {
                name: name.clone(),
                path,
                access: access.unwrap_or(AccessMode::ReadOnly),
            }
            .save(true)
        }
        ProfileCommand::List => {
            let dir = storage::config_dir(false)?;
            let mut profiles = Vec::new();
            if dir.try_exists()? {
                for entry in fs::read_dir(dir)? {
                    let path = entry?.path();
                    if path.extension().is_some_and(|ext| ext == "json") {
                        let name = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .context("Invalid profile filename")?;
                        profiles.push(load(name)?);
                    }
                }
            }
            profiles.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(serde_json::to_value(profiles)?)
        }
        ProfileCommand::Show { name } => Ok(serde_json::to_value(load(name)?)?),
        ProfileCommand::SetAccess { name, mode } => {
            let mut profile = load(name)?;
            profile.access = *mode;
            profile.save(false)
        }
        ProfileCommand::Remove { name } => {
            fs::remove_file(profile_path(name)?)
                .with_context(|| format!("Cannot remove profile {name}"))?;
            Ok(json!({"removed": name}))
        }
    }
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_' | b':' | b'=')
        })
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}

pub fn mcp(McpCommand::Config { names, client }: &McpCommand) -> Result<String> {
    let exe = env::current_exe()?;
    let command = exe.to_str().context("Executable path must be UTF-8")?;
    // Preserve an explicit config override for clients launched from a different shell.
    let config_dir = env::var_os("TURBOEDIT_CONFIG_DIR")
        .map(|dir| {
            dir.into_string()
                .map_err(|_| anyhow::anyhow!("TURBOEDIT_CONFIG_DIR must be UTF-8"))
        })
        .transpose()?;
    let mut servers = serde_json::Map::new();
    let mut toml = String::new();
    let mut lines = Vec::new();
    let mut seen = BTreeSet::new();
    for name in names {
        ensure!(seen.insert(name), "Duplicate profile {name}");
        resolve(name)?;
        let id = format!("turboedit-{name}");
        let args = ["serve", "--transport", "stdio", "--profile", name];
        match client {
            Client::Json => {
                let mut entry = json!({"command":command, "args":args});
                if let Some(dir) = &config_dir {
                    entry["env"] = json!({"TURBOEDIT_CONFIG_DIR": dir});
                }
                servers.insert(id, entry);
            }
            Client::Vscode => {
                let mut entry = json!({"type": "stdio", "command": command, "args": args});
                if let Some(dir) = &config_dir {
                    entry["env"] = json!({"TURBOEDIT_CONFIG_DIR": dir});
                }
                servers.insert(id, entry);
            }
            Client::Codex => {
                // JSON strings and arrays of strings also work as TOML basic strings and arrays.
                toml.push_str(&format!(
                    "[mcp_servers.{id}]\ncommand = {}\nargs = {}\n",
                    json!(command),
                    json!(args)
                ));
                if let Some(dir) = &config_dir {
                    toml.push_str(&format!("env.TURBOEDIT_CONFIG_DIR = {}\n", json!(dir)));
                }
                toml.push('\n');
            }
            Client::ClaudeCode => {
                let mut parts = vec![
                    "claude".to_string(),
                    "mcp".to_string(),
                    "add".to_string(),
                    "--transport".to_string(),
                    "stdio".to_string(),
                    id,
                ];
                if let Some(dir) = &config_dir {
                    parts.push("-e".to_string());
                    parts.push(shell_quote(&format!("TURBOEDIT_CONFIG_DIR={dir}")));
                }
                parts.push("--".to_string());
                parts.push(shell_quote(command));
                for arg in args {
                    parts.push(shell_quote(arg));
                }
                lines.push(parts.join(" "));
            }
        }
    }
    match client {
        Client::Json => Ok(serde_json::to_string_pretty(
            &json!({"mcpServers":servers}),
        )?),
        Client::Vscode => Ok(serde_json::to_string_pretty(&json!({"servers": servers}))?),
        Client::Codex => Ok(toml.trim_end().replace('\u{7f}', "\\u007f")),
        Client::ClaudeCode => Ok(lines.join("\n")),
    }
}
