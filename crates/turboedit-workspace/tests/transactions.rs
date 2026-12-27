#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::{fs, io, os::unix::fs::symlink, path::PathBuf};
use tempfile::TempDir;
use turboedit_workspace::*;

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    journal: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("root");
        let journal = base.join("journal");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&journal).unwrap();
        Self {
            _tmp: tmp,
            root,
            journal,
        }
    }

    fn open(&self) -> Workspace {
        Workspace::open(&self.root, &self.journal).unwrap()
    }
}

const DATA: &[u8] = b"\xff\0\r\ne\xcc\x81";
fn digest(data: &[u8]) -> Digest {
    *blake3::hash(data).as_bytes()
}
fn write(path: &str, expected: Expected) -> Edit {
    Edit::Write {
        path: path.into(),
        expected,
        content: State {
            digest: digest(DATA),
            mode: 0o751,
        },
    }
}

#[test]
fn bytes_modes_explicit_removal_and_replay() -> io::Result<()> {
    let f = Fixture::new();
    fs::write(f.root.join("old"), "text")?;
    fs::write(f.root.join("ignored"), "keep")?;
    let w = f.open();
    assert!(matches!(
        w.capture("ignored", false, io::sink()),
        Capture::Excluded
    ));
    assert!(matches!(
        w.capture("binary", true, io::sink()),
        Capture::Absent
    ));
    for path in ["", "/file", "../escape", "./x", "a//b", "x/"] {
        assert!(matches!(
            w.capture(path, true, io::sink()),
            Capture::Failed(_)
        ));
    }
    w.prepare(
        "caller/42",
        [
            write("binary", Expected::Absent),
            Edit::Remove {
                path: "old".into(),
                expected: digest(b"text"),
            },
        ],
        |_| Ok(DATA),
    )?;
    assert_eq!(f.open().recover("caller/42")?.status, Status::Prepared);
    assert!(f.root.join("old").exists());
    let result = f.open().commit("caller/42")?;
    assert_eq!(result.status, Status::Committed);
    assert_eq!(result.changes.len(), 2);
    assert!(!f.root.join("old").exists());
    assert_eq!(fs::read(f.root.join("ignored"))?, b"keep");
    let mut bytes = vec![];
    let Capture::Captured(state) = w.capture("binary", true, &mut bytes) else {
        panic!()
    };
    assert_eq!(state.mode, 0o751);
    assert_eq!(state.digest, digest(DATA));
    assert_eq!(bytes, DATA);
    assert_eq!(result.changes[0].after, Some(state));
    fs::write(f.root.join("binary"), "later")?;
    assert_eq!(f.open().recover("caller/42")?.changes, result.changes);
    assert_eq!(fs::read(f.root.join("binary"))?, b"later");
    assert!(w.prepare("caller/42", [], |_| Ok(DATA)).is_err());
    Ok(())
}

#[test]
fn rejects_links_even_after_prepare() -> io::Result<()> {
    let f = Fixture::new();
    let w = f.open();
    let a = f.root.join("a");
    let b = f.root.join("b");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    fs::write(b.join("file"), "outside")?;
    w.prepare("link", [write("a/file", Expected::Absent)], |_| Ok(DATA))?;
    fs::remove_dir(&a)?;
    symlink(&b, &a)?;
    assert!(Workspace::open(&a, &f.journal).is_err());
    assert!(Workspace::open(&f.root, &f.root).is_err());
    assert!(w.commit("link").is_err());
    assert!(matches!(
        w.capture("a/file", true, io::sink()),
        Capture::Failed(_)
    ));
    fs::remove_file(&a)?;
    fs::create_dir(&a)?;
    symlink(b.join("file"), a.join("file"))?;
    assert!(matches!(
        w.capture("a/file", true, io::sink()),
        Capture::Failed(_)
    ));
    fs::hard_link(b.join("file"), a.join("hard"))?;
    assert!(matches!(
        w.capture("a/hard", true, io::sink()),
        Capture::Failed(_)
    ));
    assert_eq!(fs::read(b.join("file"))?, b"outside");
    Ok(())
}

#[test]
fn concurrent_replacement_stops_before_first_write() -> io::Result<()> {
    let f = Fixture::new();
    let w = f.open();
    let path = f.root.join("file");
    fs::write(&path, b"old")?;
    w.prepare(
        "race",
        [
            write("first", Expected::Absent),
            write("file", Expected::Digest(digest(b"old"))),
        ],
        |_| Ok(DATA),
    )?;
    std::thread::spawn(move || {
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, b"other").unwrap();
        fs::rename(tmp, path).unwrap();
    })
    .join()
    .unwrap();
    assert!(w.commit("race").is_err());
    assert_eq!(w.status("race")?, Status::Prepared);
    assert!(!f.root.join("first").exists());
    assert_eq!(fs::read(f.root.join("file"))?, b"other");
    Ok(())
}

#[test]
fn wrong_cas_or_expectation_never_publishes() -> io::Result<()> {
    let f = Fixture::new();
    let w = f.open();
    fs::write(f.root.join("x"), b"old")?;
    for (id, expected) in [
        ("absent", Expected::Absent),
        ("bad", Expected::Digest(digest(b"other"))),
        ("cas", Expected::Digest(digest(b"old"))),
    ] {
        assert!(
            w.prepare(id, [write("x", expected)], |_| Ok(&b"wrong"[..]))
                .is_err()
        );
        assert_eq!(f.open().recover(id)?.status, Status::Unprepared);
        assert!(w.commit(id).is_err());
    }
    assert_eq!(fs::read(f.root.join("x"))?, b"old");
    Ok(())
}

#[test]
fn missing_parents_are_only_created_at_commit() -> io::Result<()> {
    let f = Fixture::new();
    let w = f.open();
    w.prepare(
        "tree",
        [
            write("a/b/c", Expected::Absent),
            write("a/b/d", Expected::Absent),
        ],
        |_| Ok(DATA),
    )?;
    assert!(!f.root.join("a").exists());
    w.commit("tree")?;
    assert_eq!(fs::read(f.root.join("a/b/c"))?, DATA);
    assert_eq!(fs::read(f.root.join("a/b/d"))?, DATA);
    Ok(())
}

#[test]
fn abandon_discards_unprepared_and_prepared_and_reserves_id() -> io::Result<()> {
    let f = Fixture::new();
    let w = f.open();

    // Abandoning an operation that was never created fails.
    assert!(w.abandon("missing").is_err());

    // Prepared operation: abandon discards draft/prepared/new-* and keeps ID reserved.
    w.prepare("prep", [write("a", Expected::Absent)], |_| Ok(DATA))?;
    assert_eq!(w.status("prep")?, Status::Prepared);
    let op_dir = f.journal.join(blake3::hash(b"prep").to_hex().as_str());
    assert!(op_dir.join("prepared").exists());
    assert!(op_dir.join("new-0").exists());

    w.abandon("prep")?;
    assert_eq!(w.status("prep")?, Status::Unprepared);
    assert!(!op_dir.join("prepared").exists());
    assert!(!op_dir.join("draft").exists());
    assert!(!op_dir.join("new-0").exists());
    assert!(w.commit("prep").is_err());
    assert!(
        w.prepare("prep", [write("b", Expected::Absent)], |_| Ok(DATA))
            .is_err()
    );

    // Unprepared operation directory (e.g. failed prepare leaving draft/new-*):
    // abandon cleans up those artifacts while keeping the ID reserved.
    assert!(
        w.prepare("failed", [write("x", Expected::Absent)], |_| Ok(
            &b"wrong"[..]
        ))
        .is_err()
    );
    let failed_dir = f.journal.join(blake3::hash(b"failed").to_hex().as_str());
    fs::write(failed_dir.join("draft"), b"partial")?;
    fs::write(failed_dir.join("new-0"), b"partial")?;
    w.abandon("failed")?;
    assert_eq!(w.status("failed")?, Status::Unprepared);
    assert!(!failed_dir.join("draft").exists());
    assert!(!failed_dir.join("new-0").exists());
    assert!(
        w.prepare("failed", [write("x", Expected::Absent)], |_| Ok(DATA))
            .is_err()
    );

    // Committed operation cannot be abandoned.
    w.prepare("done", [write("done", Expected::Absent)], |_| Ok(DATA))?;
    w.commit("done")?;
    assert_eq!(w.status("done")?, Status::Committed);
    assert!(w.abandon("done").is_err());
    assert_eq!(w.status("done")?, Status::Committed);
    assert_eq!(fs::read(f.root.join("done"))?, DATA);
    Ok(())
}

#[test]
fn debug_impl_for_workspace_is_non_exhaustive() {
    let f = Fixture::new();
    let w = f.open();
    let rendered = format!("{w:?}");
    assert!(rendered.contains("Workspace"));
    assert!(rendered.contains(".."));
}
