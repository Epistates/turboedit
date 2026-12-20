#[cfg(any(target_os = "macos", target_os = "linux"))]
fn main() -> std::io::Result<()> {
    use std::fs::{self, File};
    use turboedit_workspace::{Edit, Expected, State, Status, Workspace};

    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let root = base.join("workspace");
    let journal = base.join("journal");
    let cas = base.join("cas");
    for dir in [&root, &journal, &cas] {
        fs::create_dir(dir)?;
    }

    // Only the caller knows the CAS layout.
    let mut edits = Vec::new();
    for (path, bytes) in [
        ("notes.txt", &b"restored\r\n"[..]),
        ("assets/raw", &b"\xff\0"[..]),
    ] {
        let hash = blake3::hash(bytes);
        fs::write(cas.join(hash.to_hex().as_str()), bytes)?;
        edits.push(Edit::Write {
            path: path.into(),
            expected: Expected::Absent,
            content: State {
                digest: *hash.as_bytes(),
                mode: 0o640,
            },
        });
    }

    let op = "restore-42";
    let workspace = Workspace::open(&root, &journal)?;
    workspace.prepare(op, edits, |digest| {
        File::open(cas.join(blake3::Hash::from(digest).to_hex().as_str()))
    })?;
    // Persist authorization in the caller's audit log before commit.
    let report = workspace.commit(op)?;
    assert_eq!(report.status, Status::Committed);
    assert_eq!(fs::read(root.join("assets/raw"))?, b"\xff\0");
    // After a restart, reconcile the receipt by operation ID without reading the CAS.
    let replay = Workspace::open(&root, &journal)?.recover(op)?;
    assert_eq!(report.changes, replay.changes);
    println!("{op} verified {} changes", replay.changes.len());
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {
    eprintln!("This example requires macOS or Linux.");
}
