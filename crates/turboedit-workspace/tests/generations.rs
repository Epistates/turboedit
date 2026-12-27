#![cfg(any(target_os = "linux", target_os = "macos"))]
use std::{
    fs, io,
    os::unix::fs::{MetadataExt, symlink},
};
use turboedit_workspace::*;

fn hash(bytes: &[u8]) -> Digest {
    *blake3::hash(bytes).as_bytes()
}

fn write(name: &str, old: Option<&[u8]>, bytes: &[u8]) -> Edit {
    Edit::Write {
        path: name.into(),
        expected: old.map_or(Expected::Absent, |old| Expected::Digest(hash(old))),
        content: State {
            mode: 0o751,
            digest: hash(bytes),
        },
    }
}

fn fixture() -> io::Result<(tempfile::TempDir, GenerationStore)> {
    let tmp = tempfile::tempdir()?;
    let store = GenerationStore::create(tmp.path().canonicalize()?.join("store"))?;
    store.prepare(
        &store.read()?,
        "seed",
        ["one", "two", "sub/keep"].map(|n| write(n, None, b"old")),
        |_| Ok(&b"old"[..]),
        &StreamCopy,
    )?;
    store.commit("seed")?;
    Ok((tmp, store))
}

#[test]
fn pinned_views_survive_commit_and_control_pruning() -> io::Result<()> {
    for backend in [&NativeFork as &dyn ForkBackend, &StreamCopy] {
        let (tmp, store) = fixture()?;
        let old = store.read()?;
        let writer = GenerationStore::open(tmp.path().canonicalize()?.join("store"))?;
        let edits = [
            write("one", Some(b"old"), b"\xff\0"),
            Edit::Remove {
                path: "two".into(),
                expected: hash(b"old"),
            },
            write("sub/new", None, b"\xff\0"),
        ];
        writer.prepare(&old, "update", edits, |_| Ok(&b"\xff\0"[..]), backend)?;
        assert_eq!(writer.recover("update")?.status, Status::Prepared);
        assert_eq!(store.read()?.path(), old.path());
        let changes = writer.commit("update")?.changes;
        assert_eq!(changes.len(), 3);
        let new = store.read()?;
        assert_ne!(new.path(), old.path());
        assert_eq!(fs::read(old.path().join("one"))?, b"old");
        assert_eq!(fs::read(old.path().join("two"))?, b"old");
        assert!(!old.path().join("sub/new").exists());
        assert_eq!(fs::read(new.path().join("one"))?, b"\xff\0");
        assert!(matches!(
            new.capture("two", true, io::sink()),
            Capture::Absent
        ));
        let mut bytes = Vec::new();
        let Capture::Captured(state) = new.capture("sub/keep", true, &mut bytes) else {
            panic!()
        };
        assert_eq!(state.mode, 0o751);
        assert_eq!(bytes, b"old");
        let inode = |v: &ReadView| fs::metadata(v.path().join("sub/keep")).unwrap().ino();
        assert_ne!(inode(&old), inode(&new));
        assert_eq!(
            writer.prune("seed").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let path = old.path().to_owned();
        drop(old);
        writer.prune("seed")?;
        assert!(!path.exists());
        assert_eq!(store.recover("seed")?.changes.len(), 3);
        assert_eq!(store.read()?.path(), new.path());
        assert!(store.prune("update").is_err());
    }
    Ok(())
}

#[test]
fn stale_publication_is_rejected() -> io::Result<()> {
    let (_tmp, store) = fixture()?;
    let old = store.read()?;
    for id in ["a", "b"] {
        store.prepare(
            &old,
            id,
            [write(id, None, b"x")],
            |_| Ok(&b"x"[..]),
            &StreamCopy,
        )?;
    }
    store.commit("b")?;
    assert!(store.commit("a").is_err());
    store.abandon("a")?;
    assert_eq!(store.status("a")?, Status::Unprepared);
    assert!(store.commit("a").is_err());
    assert!(store.abandon("b").is_err());
    assert!(
        store
            .prepare(&old, "c", [], |_| Ok(io::empty()), &StreamCopy)
            .is_err()
    );
    assert!(store.read()?.path().join("b").exists());
    assert!(!store.read()?.path().join("a").exists());
    Ok(())
}

#[test]
fn concurrent_scans_never_mix_versions() -> io::Result<()> {
    let (_tmp, store) = fixture()?;
    std::thread::scope(|scope| -> io::Result<()> {
        let (done, wait) = std::sync::mpsc::sync_channel(0);
        let first = store.read()?;
        let shared = &store;
        let reader = scope.spawn(move || -> io::Result<()> {
            let before = fs::read(first.path().join("one"))?;
            wait.recv().unwrap();
            assert_eq!(fs::read(first.path().join("two"))?, before);
            for _ in 0..100 {
                let view = shared.read()?;
                let a = fs::read(view.path().join("one"))?;
                std::thread::yield_now();
                assert_eq!(a, fs::read(view.path().join("two"))?);
            }
            Ok(())
        });
        let mut old = &b"old"[..];
        for (i, data) in [b"aaa", b"bbb", b"ccc"].into_iter().enumerate() {
            let id = i.to_string();
            store.prepare(
                &store.read()?,
                &id,
                ["one", "two"].map(|n| write(n, Some(old), data)),
                |_| Ok(&data[..]),
                &StreamCopy,
            )?;
            store.commit(&id)?;
            if i == 0 {
                done.send(()).unwrap();
            }
            old = data;
        }
        reader.join().unwrap()
    })
}

#[test]
fn corrupt_fork_and_linked_input_cannot_publish() -> io::Result<()> {
    struct Broken;
    impl ForkBackend for Broken {
        fn fork_file(&self, _: &fs::File, dir: &fs::File, name: &str) -> io::Result<()> {
            StreamCopy.fork_file(&fs::File::open("/dev/null")?, dir, name)
        }
    }
    let (_tmp, store) = fixture()?;
    let view = store.read()?;
    assert!(
        store
            .prepare(&view, "bad", [], |_| Ok(io::empty()), &Broken)
            .is_err()
    );
    assert!(store.commit("bad").is_err());
    symlink("one", view.path().join("link"))?;
    assert!(
        store
            .prepare(&view, "linked", [], |_| Ok(io::empty()), &StreamCopy)
            .is_err()
    );
    assert_eq!(view.path(), store.read()?.path());
    Ok(())
}

#[test]
fn current_generation_and_debug_impls() -> io::Result<()> {
    let (_tmp, store) = fixture()?;
    let info_before = store.current_generation()?;
    let expected_seed_gen = blake3::hash(b"seed").to_hex().to_string();
    assert_eq!(info_before.generation, expected_seed_gen);

    let view = store.read()?;
    let store_dbg = format!("{store:?}");
    let view_dbg = format!("{view:?}");
    assert!(store_dbg.contains("GenerationStore") && store_dbg.contains(".."));
    assert!(view_dbg.contains("ReadView") && view_dbg.contains(".."));
    assert!(view_dbg.contains(&info_before.generation));

    // Read-only current_generation succeeds even while another thread holds the writer lock.
    let lock_file = fs::File::open(view.path().parent().unwrap().parent().unwrap().join("lock"))?;
    lock_file.try_lock().map_err(io::Error::from)?;
    assert_eq!(store.current_generation()?, info_before);
    drop(lock_file);

    store.prepare(
        &view,
        "next-op",
        [write("added", None, b"hello")],
        |_| Ok(&b"hello"[..]),
        &StreamCopy,
    )?;
    // Uncommitted prepare must not advance current_generation.
    assert_eq!(store.current_generation()?, info_before);

    store.commit("next-op")?;
    let info_after = store.current_generation()?;
    assert_eq!(
        info_after.generation,
        blake3::hash(b"next-op").to_hex().to_string()
    );
    assert_ne!(info_after.digest, info_before.digest);
    Ok(())
}
