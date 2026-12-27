//! Byte-preserving transactions. See the crate README for recovery and concurrency guarantees.
#![cfg(any(target_os = "macos", target_os = "linux"))]
#![forbid(unsafe_code)]

mod fs;
mod generations;
pub use generations::{
    ForkBackend, GenerationInfo, GenerationStore, NativeFork, ReadView, StreamCopy,
};
#[cfg(test)]
mod tests;
use fs::*;
use rustix::fs::{Mode, mkdirat};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{File, Permissions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};

/// BLAKE3 of the exact bytes.
pub type Digest = [u8; 32];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub digest: Digest,
    pub mode: u32,
}

/// Discard any partial output if capture fails.
#[derive(Debug)]
pub enum Capture {
    Excluded,
    Absent,
    Failed(io::Error),
    Captured(State),
}

#[derive(Clone, Copy, Debug)]
pub enum Expected {
    Absent,
    Digest(Digest),
}

/// Only an explicit Remove can delete a file.
#[derive(Debug)]
pub enum Edit {
    Write {
        path: String,
        expected: Expected,
        content: State,
    },
    Remove {
        path: String,
        expected: Digest,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    pub before: Option<State>,
    pub after: Option<State>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Status {
    /// No durable preparation. No workspace mutation was authorized.
    Unprepared,
    Prepared,
    Committing,
    Committed,
}

#[derive(Debug)]
pub struct Report {
    pub status: Status,
    /// Verified changes at commit time, empty before commit.
    pub changes: Vec<Change>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    change: Change,
    ancestor: Identity,
    remaining: String,
    old: Option<Identity>,
    new: Option<Identity>,
}

#[derive(Serialize, Deserialize)]
struct Plan {
    version: u32,
    id: String,
    root: Identity,
    entries: Vec<Entry>,
}

pub struct Workspace {
    root: File,
    journal: File,
}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workspace").finish_non_exhaustive()
    }
}

impl Workspace {
    /// Both directories must already exist. Use a private, trusted journal per workspace.
    pub fn open(root_path: impl AsRef<Path>, journal_path: impl AsRef<Path>) -> io::Result<Self> {
        let root = root(root_path.as_ref())?;
        let journal = fs::root(journal_path.as_ref())?;
        disjoint(&root, &journal)?;
        disjoint(&journal, &root)?;
        if identity(&root)?.0 != identity(&journal)?.0 {
            return Err(invalid("journal must be on the workspace filesystem"));
        }
        Ok(Self { root, journal })
    }

    /// Capture a caller-selected path. No directory enumeration implies absence.
    pub fn capture(&self, path: &str, include: bool, out: impl Write) -> Capture {
        capture(&self.root, path, include, out)
    }

    fn lock(&self) -> io::Result<File> {
        exclusive(&self.journal)
    }
}

const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn exclusive(dir: &File) -> io::Result<File> {
    let lock = match create(dir, "lock") {
        Err(e) if e.kind() == ErrorKind::AlreadyExists => open(dir, "lock")?,
        result => result?,
    };
    // A concurrent fork can keep a duplicate descriptor alive until exec, even
    // after the previous writer closed its lock. Retry only contention, on the
    // same descriptor, before starting any transaction work.
    let deadline = std::time::Instant::now() + LOCK_WAIT;
    let mut delay = std::time::Duration::from_micros(200);
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(std::fs::TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return Err(ErrorKind::WouldBlock.into());
                }
                std::thread::sleep(delay.min(remaining));
                delay = (delay * 2).min(std::time::Duration::from_millis(20));
            }
            Err(err) => return Err(err.into()),
        }
    }
}

impl Workspace {
    /// Stage and verify all content before authorizing any workspace mutation.
    /// Supply a fresh operation ID and a reader factory keyed by raw digest.
    pub fn prepare<R: Read>(
        &self,
        id: &str,
        edits: impl IntoIterator<Item = Edit>,
        mut reader: impl FnMut(Digest) -> io::Result<R>,
    ) -> io::Result<()> {
        let _lock = self.lock()?;
        let key = key(id)?;
        mkdirat(&self.journal, key.as_str(), Mode::from_raw_mode(0o700))?;
        self.journal.sync_all()?;
        let dir = directory(&self.journal, &key)?;
        let mut plan = Plan {
            version: 1,
            id: id.to_owned(),
            root: identity(&self.root)?,
            entries: vec![],
        };
        let mut seen = HashSet::new();
        let result = (|| {
            for (i, edit) in edits.into_iter().enumerate() {
                let (path, expected, after) = match edit {
                    Edit::Write {
                        path,
                        expected,
                        content,
                    } => (path, expected, Some(content)),
                    Edit::Remove { path, expected } => (path, Expected::Digest(expected), None),
                };
                if !seen.insert(path.clone()) {
                    return Err(invalid("duplicate path"));
                }
                let (parent_dir, rest) = ancestor(&self.root, &path)?;
                let remaining = rest.to_owned();
                let before = if rest.contains('/') {
                    None
                } else {
                    inspect(&parent_dir, rest, io::sink())?
                };
                let digest = match expected {
                    Expected::Absent => None,
                    Expected::Digest(d) => Some(d),
                };
                require(before.map(|(s, _)| s.digest) == digest, &path)?;
                let new = if let Some(state) = after {
                    if state.mode & !0o777 != 0 || state.mode & 0o400 == 0 {
                        return Err(invalid("write mode must be owner-readable and within 0777"));
                    }
                    let stage = create(&dir, &format!("new-{i}"))?;
                    require(
                        transfer(reader(state.digest)?, &stage)? == state.digest,
                        &path,
                    )?;
                    stage.set_permissions(Permissions::from_mode(state.mode))?;
                    stage.sync_all()?;
                    Some(identity(&stage)?)
                } else {
                    None
                };
                plan.entries.push(Entry {
                    change: Change {
                        path,
                        before: before.map(|v| v.0),
                        after,
                    },
                    ancestor: identity(&parent_dir)?,
                    remaining,
                    old: before.map(|v| v.1),
                    new,
                });
            }
            for path in &seen {
                for (offset, _) in path.match_indices('/') {
                    if seen.contains(&path[..offset]) {
                        return Err(invalid("file used as a parent"));
                    }
                }
            }
            let manifest = create(&dir, "draft")?;
            serde_json::to_writer(&manifest, &plan)?;
            manifest.sync_all()?;
            dir.sync_all()
        })();
        if let Err(e) = result {
            for i in 0..=plan.entries.len() {
                let _ = discard(&dir, &format!("new-{i}"));
            }
            let _ = discard(&dir, "draft");
            return Err(e);
        }
        move_new(&dir, "draft", &dir, "prepared")
    }

    /// Authorize a prepared operation or resume an interrupted commit.
    pub fn commit(&self, id: &str) -> io::Result<Report> {
        self.run(id, true)
    }

    /// Resume only operations with durable commit intent. Safe to repeat.
    pub fn recover(&self, id: &str) -> io::Result<Report> {
        self.run(id, false)
    }

    /// Inspect progress without replay, including after an I/O error or conflict.
    pub fn status(&self, id: &str) -> io::Result<Status> {
        let _lock = self.lock()?;
        match optional(directory(&self.journal, &key(id)?))? {
            Some(dir) => Ok(phase(&dir)?.0),
            None => Ok(Status::Unprepared),
        }
    }

    /// Discard an unprepared or prepared (never committed) operation cleanly
    /// while leaving its ID reserved. Rejects committing and committed operations.
    pub fn abandon(&self, id: &str) -> io::Result<()> {
        let _lock = self.lock()?;
        let dir = directory(&self.journal, &key(id)?)?;
        let (status, _) = phase(&dir)?;
        require(matches!(status, Status::Unprepared | Status::Prepared), id)?;
        discard(&dir, "prepared")?;
        discard(&dir, "draft")?;
        let mut staged = Vec::new();
        for entry in rustix::fs::Dir::read_from(&dir)? {
            let entry = entry?;
            if let Ok(name) = entry.file_name().to_str()
                && name.starts_with("new-")
            {
                staged.push(name.to_owned());
            }
        }
        for name in staged {
            discard(&dir, &name)?;
        }
        dir.sync_all()
    }

    fn run(&self, id: &str, commit: bool) -> io::Result<Report> {
        let _lock = self.lock()?;
        let Some(dir) = optional(directory(&self.journal, &key(id)?))? else {
            return pending(Status::Unprepared, commit);
        };
        let (status, file) = phase(&dir)?;
        if status == Status::Unprepared {
            return pending(status, commit);
        }
        let plan: Plan = serde_json::from_reader(open(&dir, file)?)?;
        require(
            plan.version == 1 && plan.id == id && plan.root == identity(&self.root)?,
            id,
        )?;
        if status == Status::Prepared {
            if !commit {
                return pending(status, false);
            }
            for (i, entry) in plan.entries.iter().enumerate() {
                if entry.new.is_some() {
                    require(
                        inspect(&dir, &format!("new-{i}"), io::sink())? == entry.after(),
                        &entry.change.path,
                    )?;
                }
                let (p, rest) = ancestor(&self.root, &entry.change.path)?;
                require(
                    identity(&p)? == entry.ancestor && rest == entry.remaining,
                    &entry.change.path,
                )?;
                if !rest.contains('/') {
                    require(
                        inspect(&p, rest, io::sink())? == entry.before(),
                        &entry.change.path,
                    )?;
                }
            }
            move_new(&dir, "prepared", &dir, "committing")?;
        }
        dir.sync_all()?;
        if status != Status::Committed {
            for (i, entry) in plan.entries.iter().enumerate() {
                entry.apply(&self.root, &dir, i)?;
            }
            for entry in &plan.entries {
                let (p, name) = entry.location(&self.root)?;
                require(
                    inspect(&p, name, io::sink())? == entry.after(),
                    &entry.change.path,
                )?;
                p.sync_all()?;
            }
            dir.sync_all()?;
            move_new(&dir, "committing", &dir, "committed")?;
        }
        for i in 0..plan.entries.len() {
            discard(&dir, &format!("old-{i}"))?;
        }
        dir.sync_all()?;
        Ok(Report {
            status: Status::Committed,
            changes: plan.entries.into_iter().map(|e| e.change).collect(),
        })
    }
}

fn pending(status: Status, commit: bool) -> io::Result<Report> {
    if commit {
        return Err(invalid("operation was never prepared"));
    }
    Ok(Report {
        status,
        changes: vec![],
    })
}

fn key(id: &str) -> io::Result<String> {
    if id.is_empty() {
        return Err(invalid("empty operation ID"));
    }
    Ok(blake3::hash(id.as_bytes()).to_hex().to_string())
}

fn phase(dir: &File) -> io::Result<(Status, &'static str)> {
    for (state, name) in [
        (Status::Committed, "committed"),
        (Status::Committing, "committing"),
        (Status::Prepared, "prepared"),
    ] {
        if exists(dir, name)? {
            return Ok((state, name));
        }
    }
    Ok((Status::Unprepared, ""))
}

impl Entry {
    fn location(&self, root: &File) -> io::Result<(File, &str)> {
        self.resolve(root, false)
    }

    fn resolve(&self, root: &File, create: bool) -> io::Result<(File, &str)> {
        let path = &self.change.path;
        let prefix = path
            .strip_suffix(&self.remaining)
            .ok_or_else(|| invalid("invalid journal path"))?;
        let mut dir = root.try_clone()?;
        for part in prefix.split_terminator('/') {
            if matches!(part, "" | "." | "..") {
                return Err(invalid("invalid journal ancestor"));
            }
            dir = directory(&dir, part)?;
        }
        require(identity(&dir)? == self.ancestor, path)?;
        let mut rest = self.remaining.as_str();
        while let Some((part, tail)) = rest.split_once('/') {
            if matches!(part, "" | "." | "..") {
                return Err(invalid("invalid journal descendant"));
            }
            if create {
                match mkdirat(&dir, part, Mode::from_raw_mode(0o755)) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => (),
                    Err(e) => return Err(e.into()),
                }
                dir.sync_all()?;
            }
            dir = directory(&dir, part)?;
            rest = tail;
        }
        if matches!(rest, "" | "." | "..") {
            return Err(invalid("invalid journal file"));
        }
        Ok((dir, rest))
    }

    fn before(&self) -> Option<(State, Identity)> {
        self.change.before.zip(self.old)
    }
    fn after(&self) -> Option<(State, Identity)> {
        self.change.after.zip(self.new)
    }

    fn apply(&self, root: &File, dir: &File, i: usize) -> io::Result<()> {
        let (p, name) = self.resolve(root, true)?;
        let path = &self.change.path;
        let old = format!("old-{i}");
        let new = format!("new-{i}");
        let staged = self.new.is_some() && exists(dir, &new)?;
        if staged {
            require(inspect(dir, &new, io::sink())? == self.after(), path)?;
        } else if self.new.is_some() {
            require(inspect(&p, name, io::sink())? == self.after(), path)?;
        }
        // Preserve the displaced inode until the whole batch is durably verified.
        // NOREPLACE prevents a concurrent creator from being overwritten.
        if self.old.is_some() {
            if !exists(dir, &old)? {
                require(inspect(&p, name, io::sink())? == self.before(), path)?;
                let (current, name) = self.location(root)?;
                move_new(&current, name, dir, &old)?;
            }
            match inspect(dir, &old, io::sink()) {
                Ok(value) if value == self.before() => (),
                other => {
                    move_new(dir, &old, &p, name)?;
                    other?;
                    return Err(io::Error::other(format!("replacement raced at {path}")));
                }
            }
        }
        if staged {
            let (p, name) = self.location(root)?;
            move_new(dir, &new, &p, name)?;
        }
        let (p, name) = self.location(root)?;
        require(inspect(&p, name, io::sink())? == self.after(), path)
    }
}

fn capture(root: &File, path: &str, include: bool, out: impl Write) -> Capture {
    if !include {
        return Capture::Excluded;
    }
    let result = optional(parent(root, path)).and_then(|location| match location {
        Some((dir, name)) => {
            let state = inspect(&dir, name, out)?;
            require(identity(&parent(root, path)?.0)? == identity(&dir)?, path)?;
            Ok(state)
        }
        None => Ok(None),
    });
    match result {
        Ok(Some((state, _))) => Capture::Captured(state),
        Ok(None) => Capture::Absent,
        Err(e) => Capture::Failed(e),
    }
}
