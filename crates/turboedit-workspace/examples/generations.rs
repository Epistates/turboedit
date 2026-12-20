#[cfg(any(target_os = "macos", target_os = "linux"))]
fn main() -> std::io::Result<()> {
    use std::{fs, io};
    use turboedit_workspace::{Edit, Expected, GenerationStore, NativeFork, State};

    let tmp = tempfile::tempdir()?;
    let path = tmp.path().canonicalize()?.join("generations");
    let store = GenerationStore::create(&path)?;
    let files = ["src/main.rs", "assets/raw"];
    let first = [b"fn main() {}".as_slice(), b"\xff\0"];
    let second = [b"fn main() { run() }".as_slice(), b"\x80\0"];
    let digest = |data: &[u8]| *blake3::hash(data).as_bytes();
    let publish = |id: &str, bytes: [&[u8]; 2], previous: Option<[&[u8]; 2]>| {
        let view = store.read()?;
        let edits = files.iter().enumerate().map(|(i, path)| Edit::Write {
            path: (*path).into(),
            expected: previous.map_or(Expected::Absent, |old| Expected::Digest(digest(old[i]))),
            content: State {
                digest: digest(bytes[i]),
                mode: 0o640,
            },
        });
        // Replace this tiny in-memory CAS with the caller's streaming reader.
        store.prepare(
            &view,
            id,
            edits,
            |hash| {
                bytes
                    .iter()
                    .copied()
                    .find(|data| digest(data) == hash)
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
            },
            &NativeFork,
        )?;
        store.commit(id)
    };
    publish("seed", first, None)?;
    let scan = store.read()?;
    let receipt = publish("update", second, Some(first))?;
    let latest = store.read()?;
    for (i, path) in files.iter().enumerate() {
        assert_eq!(fs::read(scan.path().join(path))?, first[i]);
        assert_eq!(fs::read(latest.path().join(path))?, second[i]);
    }
    drop(scan);
    store.prune("seed")?;
    println!(
        "Published {} changes and retired the old tree",
        receipt.changes.len()
    );
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {
    eprintln!("This example requires macOS or Linux.");
}
