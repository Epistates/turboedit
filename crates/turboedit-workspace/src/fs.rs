use crate::{Digest, State};
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
use std::{
    fs::File,
    io::{self, Error, ErrorKind, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Component, Path},
};

pub type Identity = (u64, u64);

pub fn identity(file: &File) -> io::Result<Identity> {
    let m = file.metadata()?;
    Ok((m.dev(), m.ino()))
}

pub fn invalid(message: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}

pub fn require(ok: bool, path: &str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error::other(format!("workspace conflict at {path}")))
    }
}

const SAFE: OFlags = OFlags::NOFOLLOW
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);

pub fn directory(at: &File, name: &str) -> io::Result<File> {
    Ok(fs::openat(
        at,
        name,
        SAFE | OFlags::DIRECTORY | OFlags::RDONLY,
        Mode::empty(),
    )?
    .into())
}

pub fn root(path: &Path) -> io::Result<File> {
    if path.as_os_str().is_empty() {
        return Err(invalid("empty root"));
    }
    let mut dir = File::open(if path.is_absolute() { "/" } else { "." })?;
    for part in path.components() {
        match part {
            Component::Normal(name) => {
                dir = fs::openat(
                    &dir,
                    name,
                    SAFE | OFlags::DIRECTORY | OFlags::RDONLY,
                    Mode::empty(),
                )?
                .into()
            }
            Component::CurDir | Component::RootDir => (),
            _ => return Err(invalid("parent traversal in root")),
        }
    }
    Ok(dir)
}

pub fn disjoint(a: &File, b: &File) -> io::Result<()> {
    let mut current = a.try_clone()?;
    loop {
        let here = identity(&current)?;
        if here == identity(b)? {
            return Err(invalid("journal and workspace must be separate trees"));
        }
        current = directory(&current, "..")?;
        if identity(&current)? == here {
            return Ok(());
        }
    }
}

/// Pin the deepest existing ancestor. Missing descendants are allowed only
/// for creates and are materialized after durable commit intent.
pub fn ancestor<'a>(root: &File, path: &'a str) -> io::Result<(File, &'a str)> {
    if path.contains('\0') || path.split('/').any(|p| matches!(p, "" | "." | "..")) {
        return Err(invalid("expected a clean relative path"));
    }
    let mut dir = root.try_clone()?;
    let mut rest = path;
    while let Some((part, tail)) = rest.split_once('/') {
        let Some(next) = optional(directory(&dir, part))? else {
            break;
        };
        dir = next;
        rest = tail;
    }
    Ok((dir, rest))
}

pub fn parent<'a>(root: &File, path: &'a str) -> io::Result<(File, &'a str)> {
    let (dir, rest) = ancestor(root, path)?;
    if rest.contains('/') {
        return Err(ErrorKind::NotFound.into());
    }
    Ok((dir, rest))
}

pub fn create(dir: &File, name: &str) -> io::Result<File> {
    Ok(fs::openat(
        dir,
        name,
        SAFE | OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY,
        Mode::from_raw_mode(0o600),
    )?
    .into())
}

pub fn open(dir: &File, name: &str) -> io::Result<File> {
    let file: File = fs::openat(dir, name, SAFE | OFlags::RDONLY, Mode::empty())?.into();
    let m = file.metadata()?;
    if !m.is_file() || m.nlink() != 1 {
        return Err(invalid("expected a regular file with exactly one name"));
    }
    Ok(file)
}

pub fn optional<T>(value: io::Result<T>) -> io::Result<Option<T>> {
    match value {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn exists(dir: &File, name: &str) -> io::Result<bool> {
    Ok(optional(fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(Into::into))?.is_some())
}

pub fn transfer(mut input: impl Read, mut out: impl Write) -> io::Result<Digest> {
    let mut hash = blake3::Hasher::new();
    let mut buf = [0; 32768];
    loop {
        let n = match input.read(&mut buf) {
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        hash.update(&buf[..n]);
    }
    Ok(*hash.finalize().as_bytes())
}

pub fn inspect(dir: &File, name: &str, out: impl Write) -> io::Result<Option<(State, Identity)>> {
    let Some(file) = optional(open(dir, name))? else {
        return Ok(None);
    };
    let before = file.metadata()?;
    let digest = transfer(&file, out)?;
    let after = open(dir, name)?.metadata()?;
    let stamp = |m: &std::fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mode(),
            m.ctime(),
            m.ctime_nsec(),
            m.mtime(),
            m.mtime_nsec(),
        )
    };
    require(stamp(&before) == stamp(&after), name)?;
    Ok(Some((
        State {
            digest,
            mode: before.mode() & 0o7777,
        },
        identity(&file)?,
    )))
}

pub fn move_new(from: &File, src: &str, to: &File, dst: &str) -> io::Result<()> {
    #[cfg(test)]
    crate::tests::before_move(src, dst)?;
    fs::renameat_with(from, src, to, dst, RenameFlags::NOREPLACE)?;
    to.sync_all()?;
    from.sync_all()
}

pub fn discard(dir: &File, name: &str) -> io::Result<()> {
    optional(fs::unlinkat(dir, name, AtFlags::empty()).map_err(Into::into))?;
    Ok(())
}
