use crate::Digest;
use crate::fs::{create, directory, discard, invalid, open};
use rustix::fs::{self, AtFlags, Dir, Mode};
use std::{fs::File, io, os::unix::fs::PermissionsExt};

/// Create an independent regular file under the supplied directory handle.
/// Backends are trusted code. Never modify the source or use hard links.
pub trait ForkBackend {
    fn fork_file(&self, source: &File, destination: &File, name: &str) -> io::Result<()>;
}

/// Always copy bytes. Useful on filesystems without reflinks.
pub struct StreamCopy;

impl ForkBackend for StreamCopy {
    fn fork_file(&self, mut source: &File, destination: &File, name: &str) -> io::Result<()> {
        io::copy(&mut source, &mut create(destination, name)?)?;
        Ok(())
    }
}

/// Try APFS cloning or Linux FICLONE and fall back to streaming on unsupported volumes.
pub struct NativeFork;

impl ForkBackend for NativeFork {
    fn fork_file(&self, source: &File, destination: &File, name: &str) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        let result = fs::fclonefileat(source, destination, name, fs::CloneFlags::NOOWNERCOPY);
        #[cfg(all(
            target_os = "linux",
            not(any(target_arch = "sparc", target_arch = "sparc64"))
        ))]
        let result = {
            let dest = create(destination, name)?;
            let result = fs::ioctl_ficlone(&dest, source);
            if result.is_err() {
                discard(destination, name)?;
            }
            result
        };
        #[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
        let result = Err(rustix::io::Errno::OPNOTSUPP);
        use rustix::io::Errno;
        match result {
            Ok(()) => Ok(()),
            Err(Errno::OPNOTSUPP | Errno::NOTTY | Errno::INVAL | Errno::XDEV | Errno::NOSYS) => {
                StreamCopy.fork_file(source, destination, name)
            }
            Err(e) => Err(e.into()),
        }
    }
}

pub(super) fn mkdir(dir: &File, name: &str) -> io::Result<File> {
    fs::mkdirat(dir, name, Mode::from_raw_mode(0o700))?;
    directory(dir, name)
}

fn entries(dir: &File) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for e in Dir::read_from(dir)? {
        let entry = e?;
        let name = entry
            .file_name()
            .to_str()
            .map_err(|_| invalid("non-UTF-8 filename"))?;
        if !matches!(name, "." | "..") {
            names.push(name.to_owned());
        }
    }
    names.sort_unstable();
    Ok(names)
}

fn is_dir(dir: &File, name: &str) -> io::Result<bool> {
    let stat = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    match fs::FileType::from_raw_mode(stat.st_mode) {
        fs::FileType::Directory => Ok(true),
        fs::FileType::RegularFile => Ok(false),
        _ => Err(invalid("only directories and regular files are supported")),
    }
}

pub(super) fn fork(source: &File, dest: &File, backend: &dyn ForkBackend) -> io::Result<()> {
    for name in entries(source)? {
        let (original, copy) = if is_dir(source, &name)? {
            let original = directory(source, &name)?;
            let copy = mkdir(dest, &name)?;
            fork(&original, &copy, backend)?;
            (original, copy)
        } else {
            let original = open(source, &name)?;
            backend.fork_file(&original, dest, &name)?;
            (original, open(dest, &name)?)
        };
        copy.set_permissions(original.metadata()?.permissions())?;
        copy.sync_all()?;
    }
    dest.sync_all()
}

// Frame names, modes and child hashes so different tree shapes cannot alias.
pub(super) fn digest(dir: &File) -> io::Result<Digest> {
    let mut hash = blake3::Hasher::new();
    for name in entries(dir)? {
        let (tag, mode, child) = if is_dir(dir, &name)? {
            let d = directory(dir, &name)?;
            (b'd', d.metadata()?.permissions().mode(), digest(&d)?)
        } else {
            let mut file = open(dir, &name)?;
            let mut content = blake3::Hasher::new();
            io::copy(&mut file, &mut content)?;
            (
                b'f',
                file.metadata()?.permissions().mode(),
                *content.finalize().as_bytes(),
            )
        };
        hash.update(&[tag]);
        hash.update(&(name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update(&(mode & 0o7777).to_le_bytes());
        hash.update(&child);
    }
    Ok(*hash.finalize().as_bytes())
}

pub(super) fn remove_tree(parent: &File, name: &str) -> io::Result<()> {
    let dir = directory(parent, name)?;
    for entry in entries(&dir)? {
        if is_dir(&dir, &entry)? {
            remove_tree(&dir, &entry)?;
        } else {
            discard(&dir, &entry)?;
        }
    }
    fs::unlinkat(parent, name, AtFlags::REMOVEDIR)?;
    parent.sync_all()
}
