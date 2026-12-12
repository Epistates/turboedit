//! Host-side launcher. Docker owns the workspace. Only an archive of HEAD
//! crosses into it, never a host filesystem mount or a Docker socket.
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use turboedit_tools::{PolicyConfig, RootResolver};

use crate::cli::ServeArgs;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum Isolation {
    #[default]
    Native,
    Docker,
}

const IMAGE: &str = "turboedit-go:local";
const LIMITS: &[&str] = &[
    "run",
    "--rm",
    "-i",
    "--init",
    "--pull=never",
    "--network=none",
    "--read-only",
    "--user=10001:10001",
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--pids-limit=256",
    "--memory=2g",
    "--memory-swap=2g",
    "--cpus=2",
    "--tmpfs=/tmp:rw,exec,nosuid,nodev,size=1073741824,mode=1777",
    "--workdir=/workspace",
];

fn docker(volume: &str) -> Command {
    let mut cmd = Command::new("docker");
    cmd.args(LIMITS)
        .arg("--mount")
        .arg(format!("type=volume,src={volume},dst=/workspace"));
    cmd
}

fn archive(root: &std::path::Path, tree: &str) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .args(["archive", "--format=tar", tree, "--", "."]);
    for pattern in [
        ".turboedit/**",
        ".env*",
        ".aws/**",
        ".ssh/**",
        ".kube/**",
        ".azure/**",
        ".config/gcloud/**",
        ".docker/config.json",
        ".npmrc",
        ".netrc",
        "*.pem",
        "*.key",
        "*.p12",
        "*.pfx",
        ".gnupg/**",
        "id_rsa",
        "id_ed25519",
    ] {
        cmd.arg(format!(":(exclude,glob,icase)**/{pattern}"));
    }
    cmd
}

pub fn run(
    roots: &RootResolver,
    args: &ServeArgs,
    legacy_tools: bool,
    runtime_roots: bool,
    policy: &PolicyConfig,
    log_level: &str,
) -> Result<()> {
    ensure!(
        roots.access().is_none(),
        "Docker isolation does not support --profile or --access"
    );
    ensure!(args.transport == "stdio", "Docker isolation requires stdio");
    ensure!(
        roots.len() == 1 && !runtime_roots,
        "Docker isolation requires one fixed root"
    );
    ensure!(
        !policy.auto_approve,
        "Docker isolation does not accept --auto-approve"
    );
    let root = roots.default_path();
    let prefix = Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "--show-prefix"])
        .output()
        .context("Git is required for Docker isolation")?;
    ensure!(
        prefix.status.success() && prefix.stdout.iter().all(|b| matches!(b, b'\r' | b'\n')),
        "Docker isolation requires the top level of a Git checkout"
    );
    let image = Command::new("docker")
        .args(["image", "inspect", "--format", "{{.Id}}", IMAGE])
        .output()
        .context("Docker CLI unavailable")?;
    ensure!(
        image.status.success(),
        "Docker or {IMAGE} unavailable. Build with docker build -f sandbox/Dockerfile -t {IMAGE} .\n{}",
        String::from_utf8_lossy(&image.stderr)
    );
    let image = std::str::from_utf8(&image.stdout)?.trim();
    ensure!(image.starts_with("sha256:"), "Invalid Docker image ID");

    // Keep the volume after exit so even interrupted sessions are recoverable.
    let created = Command::new("docker")
        .args(["volume", "create", "--label", "turboedit.session=true"])
        .output()?;
    ensure!(
        created.status.success(),
        "Could not create Docker volume: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let volume = std::str::from_utf8(&created.stdout)?.trim();
    ensure!(
        volume.len() == 64 && volume.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid Docker volume ID"
    );
    eprintln!("TurboEdit session volume (retained for review): {volume}");
    let mut git = archive(root, "HEAD").stdout(Stdio::piped()).spawn()?;
    let seed = docker(volume).args(["--entrypoint=/bin/sh",image,"-ec",
        "tar --no-same-owner -xf - && git init -q && git add -f -- . && git -c user.name=TurboEdit -c user.email=runner@localhost commit -q --allow-empty -m baseline"])
        .stdin(git.stdout.take().context("Git archive stream unavailable")?)
        .stdout(Stdio::null()).status();
    let archived = git.wait()?;
    ensure!(
        seed?.success() && archived.success(),
        "Could not seed isolated checkout from HEAD"
    );
    let mut server = docker(volume);
    server
        .arg(image)
        .arg("--root")
        .arg(format!("{}=/workspace", roots.default_root_name()))
        .arg("--log-level")
        .arg(log_level);
    if policy.allowlist.is_empty() {
        server.arg("--strict-policy");
    }
    server.args(["serve", "--isolation", "native", "--transport", "stdio"]);
    if legacy_tools {
        server.arg("--legacy-tools");
    }
    if args.enable_metrics {
        server.arg("--enable-metrics");
    }
    let status = server.status()?;
    ensure!(status.success(), "Docker session ended with {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_uses_limits_without_host_mounts() {
        let cmd = docker("test");
        let flags: Vec<_> = cmd.get_args().map(|v| v.to_str().unwrap()).collect();
        for required in [
            "--network=none",
            "--read-only",
            "--user=10001:10001",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--pull=never",
            "type=volume,src=test,dst=/workspace",
        ] {
            assert!(flags.contains(&required));
        }
        assert!(
            !flags
                .iter()
                .any(|v| v.contains("bind") || v.contains("docker.sock"))
        );
    }

    #[test]
    fn archive_omits_secrets_local_changes_and_sqlite_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&["init", "-q"]);
        std::fs::create_dir_all(dir.path().join("pkg/.turboedit")).unwrap();
        for name in [
            ".env",
            "pkg/.env.local",
            "pkg/cert.PEM",
            "pkg/.turboedit/snapshots.db-wal",
        ] {
            std::fs::write(dir.path().join(name), "private-marker").unwrap();
        }
        let file = dir.path().join("app.go");
        std::fs::write(&file, "committed-marker").unwrap();
        git(&["add", "-f", "."]);
        // A synthetic tree exercises archive filtering without committing
        // fixtures or invoking workstation-specific commit hooks.
        let tree = Command::new("git")
            .current_dir(dir.path())
            .arg("write-tree")
            .output()
            .unwrap();
        assert!(tree.status.success());
        let tree = std::str::from_utf8(&tree.stdout).unwrap().trim();
        std::fs::write(file, "private-marker").unwrap();
        let output = archive(dir.path(), tree).output().unwrap();
        assert!(output.status.success());
        let contents = String::from_utf8_lossy(&output.stdout);
        assert!(contents.contains("committed-marker"));
        assert!(!contents.contains("private-marker"));
    }
}
