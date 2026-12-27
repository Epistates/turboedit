//! A managed tree with atomic publication. Only the small CURRENT file is replaced.
mod tree;
pub use tree::{ForkBackend, NativeFork, StreamCopy};

use crate::fs::{
    create, directory, discard, exists, identity, invalid, move_new, open, optional, require, root,
};
use crate::{
    Capture, Change, Digest, Edit, Report, Status, Workspace, capture, exclusive, key, pending,
};
use rustix::fs::{self, Mode, OFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize, PartialEq)]
struct Head {
    generation: String,
    digest: Digest,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    id: String,
    base: Head,
    next: Head,
    changes: Vec<Change>,
}

/// Read-only metadata describing the currently published generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GenerationInfo {
    pub generation: String,
    pub digest: Digest,
}

/// A private store of immutable trees. All writers must use this API.
pub struct GenerationStore {
    dir: File,
    path: PathBuf,
}

impl std::fmt::Debug for GenerationStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenerationStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// A shared lease on one generation. Keep alive for the entire scan or subprocess.
pub struct ReadView {
    store: crate::fs::Identity,
    head: Head,
    tree: File,
    path: PathBuf,
    _lease: File,
}

impl std::fmt::Debug for ReadView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadView")
            .field("path", &self.path)
            .field("generation", &self.head.generation)
            .finish_non_exhaustive()
    }
}

impl ReadView {
    /// Stable path for trusted read-only tools. Never write through this path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn capture(&self, path: &str, include: bool, out: impl Write) -> Capture {
        capture(&self.tree, path, include, out)
    }
}

impl GenerationStore {
    /// Create a new private directory with an empty initial generation.
    pub fn create(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| invalid("invalid store name"))?;
        let parent = root(
            path.parent()
                .ok_or_else(|| invalid("missing store parent"))?,
        )?;
        let dir = tree::mkdir(&parent, name)?;
        let initial = tree::mkdir(&dir, "initial")?;
        let tree = tree::mkdir(&initial, "tree")?;
        create(&initial, "lease")?.sync_all()?;
        initial.sync_all()?;
        let store = Self { dir, path };
        store.publish(&Head {
            generation: "initial".into(),
            digest: tree::digest(&tree)?,
        })?;
        parent.sync_all()?;
        Ok(store)
    }

    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        let store = Self {
            dir: root(&path)?,
            path,
        };
        store.head()?;
        Ok(store)
    }

    fn head(&self) -> io::Result<Head> {
        // An atomic replacement can leave the opened pointer with zero links.
        let file: File = fs::openat(
            &self.dir,
            "CURRENT",
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?
        .into();
        if !file.metadata()?.is_file() {
            return Err(invalid("invalid CURRENT"));
        }
        let head: Head = serde_json::from_reader(file)?;
        let name = &head.generation;
        if name != "initial" && !(name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(invalid("invalid generation"));
        }
        Ok(head)
    }

    /// Inspect the currently published generation without acquiring the writer lock.
    pub fn current_generation(&self) -> io::Result<GenerationInfo> {
        let head = self.head()?;
        Ok(GenerationInfo {
            generation: head.generation,
            digest: head.digest,
        })
    }

    /// Pin either the entire previous tree or the entire new tree, even during commit.
    pub fn read(&self) -> io::Result<ReadView> {
        loop {
            let head = self.head()?;
            let dir = directory(&self.dir, &head.generation)?;
            let lease = open(&dir, "lease")?;
            lease.lock_shared()?;
            // Pruning may have won the race between opening CURRENT and locking.
            if self.head()? != head {
                continue;
            }
            let tree = directory(&dir, "tree")?;
            let path = self.path.join(&head.generation).join("tree");
            return Ok(ReadView {
                store: identity(&self.dir)?,
                head,
                tree,
                path,
                _lease: lease,
            });
        }
    }

    /// Fork the pinned base and verify the entire private result before publication.
    pub fn prepare<R: Read>(
        &self,
        base: &ReadView,
        id: &str,
        edits: impl IntoIterator<Item = Edit>,
        reader: impl FnMut(Digest) -> io::Result<R>,
        backend: &dyn ForkBackend,
    ) -> io::Result<()> {
        let _lock = exclusive(&self.dir)?;
        self.idle()?;
        let current = self.head()?;
        require(
            identity(&self.dir)? == base.store && current == base.head,
            id,
        )?;
        let generation = key(id)?;
        let op = tree::mkdir(&self.dir, &generation)?;
        self.dir.sync_all()?;
        let tree = tree::mkdir(&op, "tree")?;
        let journal = tree::mkdir(&op, "journal")?;
        create(&op, "lease")?.sync_all()?;
        op.sync_all()?;
        let result = (|| {
            tree::fork(&base.tree, &tree, backend)?;
            require(tree::digest(&tree)? == base.head.digest, id)?;
            // The existing transaction engine only mutates a private candidate.
            let candidate = Workspace {
                root: tree,
                journal,
            };
            candidate.prepare(id, edits, reader)?;
            let report = candidate.commit(id)?;
            let next = Head {
                generation,
                digest: tree::digest(&candidate.root)?,
            };
            let receipt = Receipt {
                id: id.to_owned(),
                base: current,
                next,
                changes: report.changes,
            };
            let draft = create(&op, "draft")?;
            serde_json::to_writer(&draft, &receipt)?;
            draft.sync_all()
        })();
        if let Err(error) = result {
            let _ = tree::remove_tree(&op, "tree");
            return Err(error);
        }
        move_new(&op, "draft", &op, "prepared")
    }

    fn idle(&self) -> io::Result<()> {
        if exists(&self.dir, "publishing")? {
            return Err(io::Error::other("recover pending publication first"));
        }
        Ok(())
    }

    fn publish(&self, head: &Head) -> io::Result<()> {
        discard(&self.dir, "next")?;
        let file = create(&self.dir, "next")?;
        serde_json::to_writer(&file, head)?;
        file.sync_all()?;
        #[cfg(test)]
        crate::tests::before_move("next", "CURRENT")?;
        fs::renameat(&self.dir, "next", &self.dir, "CURRENT")?;
        self.dir.sync_all()
    }

    /// The only operation allowed to start publication.
    pub fn commit(&self, id: &str) -> io::Result<Report> {
        self.run(id, true)
    }

    /// Resume durable publication intent. Prepared trees remain private.
    pub fn recover(&self, id: &str) -> io::Result<Report> {
        self.run(id, false)
    }

    /// Discover the operation to recover after a process crash.
    pub fn pending_publication(&self) -> io::Result<Option<String>> {
        let _lock = exclusive(&self.dir)?;
        Ok(self.intent()?.map(|r| r.id))
    }

    fn intent(&self) -> io::Result<Option<Receipt>> {
        optional(open(&self.dir, "publishing"))?
            .map(|f| Ok(serde_json::from_reader(f)?))
            .transpose()
    }

    pub fn status(&self, id: &str) -> io::Result<Status> {
        let _lock = exclusive(&self.dir)?;
        let Some(op) = optional(directory(&self.dir, &key(id)?))? else {
            return Ok(Status::Unprepared);
        };
        if self.intent()?.is_some_and(|r| r.id == id) {
            return Ok(Status::Committing);
        }
        Ok(crate::phase(&op)?.0)
    }

    fn run(&self, id: &str, commit: bool) -> io::Result<Report> {
        let _lock = exclusive(&self.dir)?;
        let generation = key(id)?;
        let Some(op) = optional(directory(&self.dir, &generation))? else {
            return pending(Status::Unprepared, commit);
        };
        let (status, file) = crate::phase(&op)?;
        let receipt: Receipt = match status {
            Status::Committed => serde_json::from_reader(open(&op, file)?)?,
            Status::Prepared if commit => {
                self.idle()?;
                serde_json::from_reader(open(&op, file)?)?
            }
            Status::Prepared => return pending(status, false),
            _ => match self.intent()? {
                Some(r) if r.id == id => r,
                _ => return pending(Status::Unprepared, commit),
            },
        };
        require(
            receipt.id == id && receipt.next.generation == generation,
            id,
        )?;
        if status != Status::Committed {
            let current = self.head()?;
            require(
                current == receipt.base || (status != Status::Prepared && current == receipt.next),
                id,
            )?;
            require(
                tree::digest(&directory(&op, "tree")?)? == receipt.next.digest,
                id,
            )?;
            if status == Status::Prepared {
                let base = directory(&self.dir, &current.generation)?;
                require(
                    tree::digest(&directory(&base, "tree")?)? == current.digest,
                    id,
                )?;
                // One global intent serializes crash recovery across competing writers.
                move_new(&op, "prepared", &self.dir, "publishing")?;
            }
            self.dir.sync_all()?;
            if current == receipt.base {
                self.publish(&receipt.next)?;
            }
            move_new(&self.dir, "publishing", &op, "committed")?;
        }
        Ok(Report {
            status: Status::Committed,
            changes: receipt.changes,
        })
    }

    /// Release a failed, stale or unwanted private candidate. The ID stays
    /// reserved. No publication may be in progress, even for another ID.
    pub fn abandon(&self, id: &str) -> io::Result<()> {
        let _lock = exclusive(&self.dir)?;
        self.idle()?;
        let generation = key(id)?;
        require(self.head()?.generation != generation, id)?;
        let op = directory(&self.dir, &generation)?;
        require(!exists(&op, "committed")?, id)?;
        discard(&op, "prepared")?;
        discard(&op, "draft")?;
        op.sync_all()?;
        for name in ["tree", "journal"] {
            if exists(&op, name)? {
                tree::remove_tree(&op, name)?;
            }
        }
        Ok(())
    }

    /// Reclaim a superseded tree, retaining its audit receipt. A pinned tree
    /// returns WouldBlock. Repeating after a crash resumes cleanup.
    pub fn prune(&self, id: &str) -> io::Result<()> {
        let _lock = exclusive(&self.dir)?;
        self.idle()?;
        let generation = key(id)?;
        require(self.head()?.generation != generation, id)?;
        let op = directory(&self.dir, &generation)?;
        require(exists(&op, "committed")?, id)?;
        let lease = open(&op, "lease")?;
        lease.try_lock()?;
        for name in ["tree", "journal"] {
            if exists(&op, name)? {
                tree::remove_tree(&op, name)?;
            }
        }
        Ok(())
    }
}
