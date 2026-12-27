//! Per-user configuration and SQLite storage. Only the operator CLI runs cleanup.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use crate::{FileToolsConfig, RootInfo, RootResolver, SnapshotStore};
use turboedit_core::{Error, Result};

const FILES: [&str; 5] = [
    "roots.json",
    "snapshots.db",
    "snapshots.db-wal",
    "snapshots.db-shm",
    "snapshots.db-journal",
];

/// The override replaces ~/.turboedit, including both configuration and data.
pub fn profiles_dir() -> Result<PathBuf> {
    #[cfg(test)]
    let home = {
        thread_local! {
            static STATE: tempfile::TempDir = tempfile::tempdir().unwrap();
        }
        STATE.with(|dir| dir.path().to_owned())
    };
    #[cfg(not(test))]
    let home = match std::env::var_os("TURBOEDIT_CONFIG_DIR") {
        Some(path) => PathBuf::from(path),
        None => std::env::home_dir()
            .ok_or_else(|| Error::Other("Cannot locate home directory".into()))?
            .join(".turboedit"),
    };
    if !home.is_absolute() {
        return Err(Error::Other("TURBOEDIT_CONFIG_DIR must be absolute".into()));
    }
    let profiles = home.join("profiles");
    for dir in [&home, &profiles] {
        if dir.is_symlink() {
            return Err(Error::path_traversal(dir.clone()));
        }
    }
    Ok(profiles)
}

pub fn config_dir(create: bool) -> Result<PathBuf> {
    let dir = profiles_dir()?.join("config");
    if create {
        private_dir(&dir)?;
    } else if dir.is_symlink() {
        return Err(Error::path_traversal(dir));
    }
    Ok(dir)
}

fn private_dir(dir: &Path) -> Result<()> {
    if dir.is_symlink() {
        return Err(Error::path_traversal(dir.into()));
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn regular_file(path: &Path) -> io::Result<bool> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Ok(false);
        }
    }
    Ok(meta.is_file())
}

fn check_file(path: &Path) -> Result<()> {
    match regular_file(path) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::path_traversal(path.into())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

// Serialize opening a workspace with removal of its directory. The shared
// roots.json lock then protects it for the lifetime of the SQLite connection.
fn registry_lock(base: &Path, create: bool) -> Result<File> {
    let path = base.join(".lock");
    check_file(&path)?;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.lock()?;
    Ok(file)
}

pub(crate) fn open(
    roots: &RootResolver,
    config: &FileToolsConfig,
) -> Result<(SnapshotStore, PathBuf)> {
    let entries = roots.list();
    if entries.is_empty() || !roots.default_path().is_dir() {
        return Err(Error::Other("Workspace directory is unavailable".into()));
    }
    // Reject lossy path conversions instead of sharing a store across different paths.
    for entry in &entries {
        let path = roots.resolve_named_root(&entry.name)?.root_path;
        if !path.is_absolute() || path != Path::new(&entry.path) {
            return Err(Error::Other(
                "Snapshot roots must be absolute UTF-8 paths".into(),
            ));
        }
    }
    let identity = serde_json::to_vec(&entries).map_err(|e| Error::Other(e.to_string()))?;
    let base = match &config.snapshot_dir {
        Some(path) if path.is_absolute() && !path.is_symlink() => path.join("db"),
        Some(_) => {
            return Err(Error::Other(
                "Snapshot directory must be absolute and cannot be a symlink".into(),
            ));
        }
        None => profiles_dir()?.join("db"),
    };
    private_dir(&base)?;
    let registry = registry_lock(&base, true)?;
    let dir = base.join(blake3::hash(&identity).to_hex().as_str());
    private_dir(&dir)?;
    for name in FILES {
        check_file(&dir.join(name))?;
    }
    let marker = dir.join("roots.json");
    if !marker.try_exists()? && fs::read_dir(&dir)?.next().is_some() {
        return Err(Error::Other(
            "Refusing to adopt an unmarked snapshot directory".into(),
        ));
    }
    let mut marker_options = OpenOptions::new();
    marker_options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        marker_options.mode(0o600);
    }
    match marker_options.open(&marker) {
        Ok(mut file) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(&identity)?;
            file.sync_all()?;
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
            }
            if fs::read(&marker)? != identity {
                return Err(Error::Other("Snapshot root identity mismatch".into()));
            }
        }
        Err(e) => return Err(e.into()),
    }
    let lease = File::options().read(true).write(true).open(marker)?;
    lease.lock_shared()?;
    lease.set_modified(SystemTime::now())?;
    drop(registry);
    let db = dir.join("snapshots.db");
    let store = SnapshotStore::new(&db, config.sqlite_wal_mode)?.with_lease(lease);
    Ok((store, db))
}

#[derive(serde::Serialize)]
pub struct StaleStore {
    pub directory: PathBuf,
    pub roots: Vec<RootInfo>,
    pub bytes: u64,
}

/// Only consider inactive TurboEdit stores whose entire workspace is gone.
/// No database is opened or modified during a preview.
pub fn cleanup(days: u32, apply: bool) -> Result<Vec<StaleStore>> {
    let base = profiles_dir()?.join("db");
    if base.is_symlink() {
        return Err(Error::path_traversal(base));
    }
    if !base.try_exists()? || !base.join(".lock").try_exists()? {
        return Ok(Vec::new());
    }
    let age = Duration::from_secs(u64::from(days) * 86_400);
    let mut stores = Vec::new();
    for entry in fs::read_dir(&base)? {
        let entry = entry?;
        let id = entry.file_name();
        let Some(id) = id.to_str() else { continue };
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let _registry = registry_lock(&base, false)?;
        let dir = entry.path();
        if dir.is_symlink() || !dir.is_dir() {
            continue;
        }
        if let Some(store) = inspect(&dir, id, age, apply)? {
            stores.push(store);
        }
    }
    stores.sort_by(|a, b| a.directory.cmp(&b.directory));
    Ok(stores)
}

fn inspect(dir: &Path, id: &str, age: Duration, apply: bool) -> Result<Option<StaleStore>> {
    let marker = dir.join("roots.json");
    if !regular_file(&marker).unwrap_or(false) {
        return Ok(None);
    }
    let mut lease = File::options().read(true).write(true).open(&marker)?;
    match lease.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    let mut data = Vec::new();
    Read::by_ref(&mut lease)
        .take(1024 * 1024)
        .read_to_end(&mut data)?;
    if lease.metadata()?.len() != data.len() as u64 {
        return Ok(None);
    }
    if blake3::hash(&data).to_hex().as_str() != id {
        return Ok(None);
    }
    let Ok(roots) = serde_json::from_slice::<Vec<RootInfo>>(&data) else {
        return Ok(None);
    };
    if roots.is_empty() || roots.iter().any(|root| {
        let path = Path::new(&root.path);
        !path.is_absolute()
            || !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
    }) {
        return Ok(None);
    }
    let mut bytes = 0;
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !FILES.iter().any(|name| entry.file_name() == *name) || !regular_file(&path)? {
            return Ok(None);
        }
        let meta = entry.metadata()?;
        if !meta
            .modified()?
            .elapsed()
            .is_ok_and(|elapsed| elapsed >= age)
        {
            return Ok(None);
        }
        bytes += meta.len();
        if path != marker {
            files.push(path);
        }
    }
    if !files.contains(&dir.join("snapshots.db")) {
        return Ok(None);
    }
    if apply {
        for path in files {
            fs::remove_file(path)?;
        }
        drop(lease);
        fs::remove_file(marker)?;
        fs::remove_dir(dir)?;
    }
    Ok(Some(StaleStore {
        directory: dir.into(),
        roots,
        bytes,
    }))
}
