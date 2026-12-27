use super::*;
use std::{cell::RefCell, fs, os::unix::fs::symlink, path::PathBuf, process::Command};

type Hook = Box<dyn Fn(&str, &str) -> io::Result<()>>;
thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

pub fn before_move(src: &str, dst: &str) -> io::Result<()> {
    HOOK.with_borrow(|hook| match hook {
        Some(run) => run(src, dst),
        None => Ok(()),
    })
}

fn fixture() -> io::Result<(tempfile::TempDir, PathBuf, Workspace)> {
    let tmp = tempfile::tempdir()?;
    let base = tmp.path().canonicalize()?;
    let root = base.join("root");
    let journal = base.join("journal");
    fs::create_dir(&root)?;
    fs::create_dir(&journal)?;
    fs::write(root.join("second"), "old")?;
    let w = Workspace::open(&root, journal)?;
    let content = State {
        digest: *blake3::hash(b"new").as_bytes(),
        mode: 0o600,
    };
    w.prepare(
        "op",
        [
            Edit::Write {
                path: "first".into(),
                expected: Expected::Absent,
                content,
            },
            Edit::Write {
                path: "second".into(),
                expected: Expected::Digest(*blake3::hash(b"old").as_bytes()),
                content,
            },
        ],
        |_| Ok(&b"new"[..]),
    )?;
    Ok((tmp, root, w))
}

#[test]
fn disk_full_mid_commit() -> io::Result<()> {
    let (_tmp, root, w) = fixture()?;
    HOOK.set(Some(Box::new(|src, _| {
        if src == "new-1" {
            return Err(rustix::io::Errno::NOSPC.into());
        }
        Ok(())
    })));
    let failed = w.commit("op");
    HOOK.set(None);
    assert_eq!(failed.unwrap_err().kind(), ErrorKind::StorageFull);
    assert_eq!(w.status("op")?, Status::Committing);
    assert_eq!(fs::read(root.join("first"))?, b"new");
    assert!(!root.join("second").exists());
    assert_eq!(w.recover("op")?.changes.len(), 2);
    assert_eq!(fs::read(root.join("second"))?, b"new");
    Ok(())
}

#[test]
fn restart_after_process_exit() -> io::Result<()> {
    const CHILD: &str = "TURBOEDIT_WORKSPACE_TEST_CHILD";
    if let Some(base) = std::env::var_os(CHILD) {
        let base = PathBuf::from(base);
        let w = Workspace::open(base.join("root"), base.join("journal"))?;
        HOOK.set(Some(Box::new(|src, _| {
            if src == "second" {
                std::process::exit(73);
            }
            Ok(())
        })));
        w.commit("op")?;
        panic!("missed interruption");
    }
    let (tmp, root, w) = fixture()?;
    drop(w);
    let status = Command::new(std::env::current_exe()?)
        .args(["--exact", "tests::restart_after_process_exit"])
        .env(CHILD, tmp.path().canonicalize()?)
        .status()?;
    assert_eq!(status.code(), Some(73));
    assert_eq!(fs::read(root.join("first"))?, b"new");
    assert_eq!(fs::read(root.join("second"))?, b"old");
    let w = Workspace::open(&root, root.with_file_name("journal"))?;
    assert_eq!(w.status("op")?, Status::Committing);
    let report = w.recover("op")?;
    assert_eq!(report.status, Status::Committed);
    assert_eq!(report.changes.len(), 2);
    assert_eq!(fs::read(root.join("second"))?, b"new");
    Ok(())
}

#[test]
fn link_swapped_immediately_before_rename() -> io::Result<()> {
    let (_tmp, root, w) = fixture()?;
    let target = root.join("second");
    let outside = root.with_file_name("outside");
    fs::write(&outside, b"untouched")?;
    HOOK.set(Some(Box::new(move |src, _| {
        if src == "second" {
            fs::rename(&target, target.with_file_name("saved"))?;
            symlink(target.with_file_name("../outside"), &target)?;
        }
        Ok(())
    })));
    let result = w.commit("op");
    HOOK.set(None);
    assert!(result.is_err());
    assert!(root.join("second").is_symlink());
    assert_eq!(fs::read(outside)?, b"untouched");
    assert_eq!(fs::read(root.join("saved"))?, b"old");
    Ok(())
}

#[test]
fn damaged_stage_does_not_start_commit() -> io::Result<()> {
    let (_tmp, root, w) = fixture()?;
    let stage = root
        .with_file_name("journal")
        .join(key("op")?)
        .join("new-1");
    fs::write(stage, "corrupt")?;
    assert!(w.commit("op").is_err());
    assert_eq!(w.status("op")?, Status::Prepared);
    assert!(!root.join("first").exists());
    assert_eq!(fs::read(root.join("second"))?, b"old");
    Ok(())
}

#[test]
fn generation_crash_boundary() -> io::Result<()> {
    const CHILD: &str = "TURBOEDIT_TEST_GENERATION_CHILD";
    if let Some(store) = std::env::var_os(CHILD) {
        let w = GenerationStore::open(store)?;
        let stop = std::env::var("TURBOEDIT_TEST_STOP").unwrap();
        HOOK.set(Some(Box::new(move |src, _| {
            if src == stop {
                std::process::exit(74);
            }
            Ok(())
        })));
        w.commit("op")?;
        panic!("publication did not stop");
    }
    for (stop, visible) in [("next", false), ("publishing", true)] {
        let temp = tempfile::tempdir()?;
        let path = temp.path().canonicalize()?.join("managed");
        let w = GenerationStore::create(&path)?;
        let old = w.read()?;
        let edits = ["first", "second"].map(|path| Edit::Write {
            path: path.into(),
            expected: Expected::Absent,
            content: State {
                digest: *blake3::hash(b"x").as_bytes(),
                mode: 0o600,
            },
        });
        w.prepare(&old, "op", edits, |_| Ok(&b"x"[..]), &NativeFork)?;
        let status = Command::new(std::env::current_exe()?)
            .args(["--exact", "tests::generation_crash_boundary"])
            .env(CHILD, &path)
            .env("TURBOEDIT_TEST_STOP", stop)
            .status()?;
        assert_eq!(status.code(), Some(74));
        let reopened = GenerationStore::open(&path)?;
        assert_eq!(reopened.pending_publication()?.as_deref(), Some("op"));
        assert_eq!(reopened.status("op")?, Status::Committing);
        let pinned = reopened.read()?;
        assert!(
            reopened
                .prepare(&pinned, "other", [], |_| Ok(io::empty()), &StreamCopy)
                .is_err()
        );
        for name in ["first", "second"] {
            assert_eq!(pinned.path().join(name).exists(), visible);
        }
        let receipt = reopened.recover("op")?;
        assert_eq!(receipt.status, Status::Committed);
        assert_eq!(receipt.changes.len(), 2);
        assert_eq!(reopened.pending_publication()?, None);
        assert_eq!(reopened.commit("op")?.changes, receipt.changes);
        for name in ["first", "second"] {
            assert!(!old.path().join(name).exists());
            assert_eq!(pinned.path().join(name).exists(), visible);
            assert_eq!(fs::read(reopened.read()?.path().join(name))?, b"x");
        }
    }
    Ok(())
}

/// A copy of the lock descriptor outlives its owner while a child forked at that moment has not
/// yet exec'd. The next operation must wait that out instead of failing at once.
#[test]
fn lock_held_briefly_by_another_descriptor_is_waited_for() -> io::Result<()> {
    let (_tmp, root, w) = fixture()?;
    let holder = fs::File::open(root.with_file_name("journal").join("lock"))?;
    holder.try_lock().map_err(io::Error::from)?;
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        drop(holder);
    });
    w.commit("op")?;
    release.join().unwrap();
    assert_eq!(w.status("op")?, Status::Committed);
    Ok(())
}

/// A lock that stays held is still reported, after the wait.
#[test]
fn lock_that_stays_held_fails_with_would_block() -> io::Result<()> {
    let (_tmp, root, w) = fixture()?;
    let holder = fs::File::open(root.with_file_name("journal").join("lock"))?;
    holder.try_lock().map_err(io::Error::from)?;
    let started = std::time::Instant::now();
    let err = w.commit("op").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::WouldBlock);
    assert!(started.elapsed() >= LOCK_WAIT);
    assert!(!root.join("first").exists());
    assert_eq!(fs::read(root.join("second"))?, b"old");
    drop(holder);
    assert_eq!(w.status("op")?, Status::Prepared);
    Ok(())
}

#[test]
fn abandon_rejects_committing_operation() -> io::Result<()> {
    let (_tmp, root, w) = fixture()?;
    HOOK.set(Some(Box::new(|src, _| {
        if src == "new-1" {
            return Err(rustix::io::Errno::NOSPC.into());
        }
        Ok(())
    })));
    let failed = w.commit("op");
    HOOK.set(None);
    assert_eq!(failed.unwrap_err().kind(), ErrorKind::StorageFull);
    assert_eq!(w.status("op")?, Status::Committing);
    assert!(w.abandon("op").is_err());
    assert_eq!(w.status("op")?, Status::Committing);
    // Operation remains recoverable after rejected abandon.
    let report = w.recover("op")?;
    assert_eq!(report.status, Status::Committed);
    assert_eq!(fs::read(root.join("second"))?, b"new");
    Ok(())
}
