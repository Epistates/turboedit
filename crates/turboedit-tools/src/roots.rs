//! Named filesystem roots and path confinement.
//!
//! A server may expose more than one filesystem root. Paths without an
//! explicit root continue to use the configured default root; paths prefixed
//! with `@name/` select another root. Every resolved path is lexically
//! normalized and canonicalized before it is returned, so `..` and symlinks
//! cannot escape the selected root.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use turboedit_core::{Error, Result};

/// Fixed access for a server session. Without a preset the original
/// command policy and writable filesystem behavior apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccessMode {
    ReadOnly,
    ReadWrite,
    AllowAll,
}

/// Configuration entry for a named root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedRoot {
    /// Stable alias used in `@alias/path` tool paths.
    pub name: String,
    /// Directory exposed under this alias.
    pub path: PathBuf,
}

impl NamedRoot {
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
        }
    }

    /// Parse a `NAME=PATH` CLI/config value. The first `=` separates the
    /// alias from the path so paths may themselves contain `=`.
    pub fn parse_spec(spec: &str) -> std::result::Result<Self, String> {
        let (name, path) = spec
            .split_once('=')
            .ok_or_else(|| format!("root `{spec}` must use NAME=PATH syntax"))?;
        if name.is_empty() {
            return Err(format!("root `{spec}` has an empty name"));
        }
        if path.is_empty() {
            return Err(format!("root `{spec}` has an empty path"));
        }
        validate_root_name(name)?;
        Ok(Self::new(name, PathBuf::from(path)))
    }
}

/// Serializable information about one configured root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootInfo {
    pub name: String,
    pub path: String,
    pub is_default: bool,
}

/// A path resolved against one of the configured roots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRootPath {
    pub root_name: String,
    pub root_path: PathBuf,
    pub path: PathBuf,
    pub relative_path: PathBuf,
    is_default: bool,
    has_multiple_roots: bool,
}

impl ResolvedRootPath {
    /// Path used in tool responses and snapshot keys. The default root keeps
    /// the historical relative form; other roots use `@name/relative` so two
    /// roots cannot collide.
    pub fn qualified_path(&self) -> String {
        format_qualified_path(
            &self.root_name,
            &self.relative_path,
            self.is_default,
            self.has_multiple_roots,
        )
    }
}

#[derive(Debug)]
struct RootState {
    roots: BTreeMap<String, PathBuf>,
    default_root: String,
}

/// Cloneable, thread-safe collection of named roots.
#[derive(Debug, Clone)]
pub struct RootResolver {
    inner: Arc<RwLock<RootState>>,
    // The default root is immutable for the lifetime of the server. Keep its
    // path outside the lock so `working_dir()` can retain its borrowed API.
    default_root: String,
    default_path: PathBuf,
    access: Option<AccessMode>,
}

impl RootResolver {
    /// Create a resolver with one root named `workspace`.
    pub fn single(path: impl AsRef<Path>) -> Self {
        let raw = path.as_ref();
        let canonical = raw.canonicalize().unwrap_or_else(|_| raw.to_path_buf());
        let mut roots = BTreeMap::new();
        roots.insert("workspace".to_string(), canonical.clone());
        Self {
            inner: Arc::new(RwLock::new(RootState {
                roots,
                default_root: "workspace".to_string(),
            })),
            default_root: "workspace".to_string(),
            default_path: canonical,
            access: None,
        }
    }

    /// Build a resolver from explicit named roots.
    ///
    /// Every root must name an existing directory. When `default_root` is
    /// omitted, the first supplied root becomes the default.
    pub fn new(roots: Vec<NamedRoot>, default_root: Option<String>) -> Result<Self> {
        if roots.is_empty() {
            return Err(Error::InvalidInput {
                message: "At least one filesystem root is required".to_string(),
            });
        }

        let requested_default = default_root.unwrap_or_else(|| roots[0].name.clone());
        let mut resolved = BTreeMap::new();

        for root in roots {
            validate_root_name(&root.name).map_err(|message| Error::InvalidInput { message })?;
            if resolved.contains_key(&root.name) {
                return Err(Error::InvalidInput {
                    message: format!("Duplicate filesystem root name `{}`", root.name),
                });
            }
            let canonical = root.path.canonicalize().map_err(|error| {
                Error::Other(format!(
                    "Filesystem root `{}` at {} is not accessible: {error}",
                    root.name,
                    root.path.display()
                ))
            })?;
            if !canonical.is_dir() {
                return Err(Error::InvalidInput {
                    message: format!(
                        "Filesystem root `{}` is not a directory: {}",
                        root.name,
                        canonical.display()
                    ),
                });
            }
            resolved.insert(root.name, canonical);
        }

        let default_path =
            resolved
                .get(&requested_default)
                .cloned()
                .ok_or_else(|| Error::InvalidInput {
                    message: format!(
                        "Default root `{requested_default}` is not present in --root entries"
                    ),
                })?;

        Ok(Self {
            inner: Arc::new(RwLock::new(RootState {
                roots: resolved,
                default_root: requested_default.clone(),
            })),
            default_root: requested_default,
            default_path,
            access: None,
        })
    }

    /// Apply a fixed preset to all roots before constructing the toolkits.
    pub fn with_access(mut self, access: AccessMode) -> Self {
        self.access = Some(access);
        self
    }

    pub fn access(&self) -> Option<AccessMode> {
        self.access
    }

    pub(crate) fn read_only(&self) -> bool {
        self.access == Some(AccessMode::ReadOnly)
    }

    pub(crate) fn require_write(&self) -> Result<()> {
        if self.read_only() {
            return Err(Error::Other("Permission denied: read-only access".into()));
        }
        Ok(())
    }

    pub(crate) fn permits_processes(&self) -> bool {
        matches!(self.access, None | Some(AccessMode::AllowAll))
    }

    pub(crate) fn require_processes(&self) -> Result<()> {
        if !self.permits_processes() {
            return Err(Error::Other(
                "Permission denied: this access mode disables commands and Git".into(),
            ));
        }
        Ok(())
    }

    /// Number of configured roots.
    pub fn len(&self) -> usize {
        self.inner
            .read()
            .map(|state| state.roots.len())
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_multi_root(&self) -> bool {
        self.len() > 1
    }

    pub fn default_root_name(&self) -> &str {
        &self.default_root
    }

    pub fn default_path(&self) -> &Path {
        &self.default_path
    }

    /// Return all roots, with the default root first.
    pub fn list(&self) -> Vec<RootInfo> {
        let Ok(state) = self.inner.read() else {
            return Vec::new();
        };
        let mut roots: Vec<RootInfo> = state
            .roots
            .iter()
            .map(|(name, path)| RootInfo {
                name: name.clone(),
                path: path.display().to_string(),
                is_default: name == &state.default_root,
            })
            .collect();
        roots.sort_by_key(|root| (!root.is_default, root.name.clone()));
        roots
    }

    /// Add a root at runtime. Runtime policy is enforced by the caller; this
    /// method only validates the name and directory.
    pub fn add(&self, name: String, path: impl AsRef<Path>) -> Result<RootInfo> {
        validate_root_name(&name).map_err(|message| Error::InvalidInput { message })?;
        let canonical = canonicalize_root_directory(&name, path.as_ref())?;
        self.insert(name, canonical)
    }

    /// Add a root only if its canonical path still matches a path that was
    /// previously approved. This prevents a symlink swap between an approval
    /// prompt and root insertion from exposing a different directory.
    pub(crate) fn add_approved(&self, name: String, approved_path: &Path) -> Result<RootInfo> {
        validate_root_name(&name).map_err(|message| Error::InvalidInput { message })?;
        let canonical = canonicalize_root_directory(&name, approved_path)?;
        if canonical != approved_path {
            return Err(Error::InvalidInput {
                message: format!(
                    "Filesystem root `{name}` changed after approval; refusing to add it"
                ),
            });
        }
        self.insert(name, canonical)
    }

    fn insert(&self, name: String, canonical: PathBuf) -> Result<RootInfo> {
        let mut state = self
            .inner
            .write()
            .map_err(|error| Error::Other(format!("Root registry lock poisoned: {error}")))?;
        if state.roots.contains_key(&name) {
            return Err(Error::InvalidInput {
                message: format!("Filesystem root `{name}` is already configured"),
            });
        }
        state.roots.insert(name.clone(), canonical.clone());
        Ok(RootInfo {
            is_default: name == state.default_root,
            name,
            path: canonical.display().to_string(),
        })
    }

    /// Resolve an exact configured root name without interpreting `@name` as a
    /// user-facing path. Internal root selectors must use this so single-root
    /// compatibility for literal `@filename` paths cannot hide a typo.
    pub fn resolve_named_root(&self, name: &str) -> Result<ResolvedRootPath> {
        let state = self
            .inner
            .read()
            .map_err(|error| Error::Other(format!("Root registry lock poisoned: {error}")))?;
        let root_path = state
            .roots
            .get(name)
            .cloned()
            .ok_or_else(|| Error::InvalidInput {
                message: format!(
                    "Filesystem root `{name}` is not configured. Available roots: {}",
                    state.roots.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
            })?;
        Ok(ResolvedRootPath {
            root_name: name.to_string(),
            root_path: root_path.clone(),
            path: root_path,
            relative_path: PathBuf::new(),
            is_default: name == state.default_root,
            has_multiple_roots: state.roots.len() > 1,
        })
    }

    /// Resolve a tool's `root` argument. In addition to exact configured
    /// root names, accept `.`, absolute paths inside any configured root,
    /// and `@name/path` selectors. Absolute paths may point at a
    /// subdirectory; the returned value identifies both the containing root
    /// and the selected scan directory.
    pub fn resolve_root_selector(&self, selector: &str) -> Result<ResolvedRootPath> {
        match self.resolve_named_root(selector) {
            Ok(resolved) => return Ok(resolved),
            Err(Error::InvalidInput { .. }) => {}
            Err(error) => return Err(error),
        }

        let looks_like_path = selector == "."
            || selector == ".."
            || selector.starts_with("./")
            || selector.starts_with("../")
            || selector.starts_with('@')
            || selector.contains('/')
            || selector.contains('\\')
            || Path::new(selector).is_absolute();
        if let Some((name, _)) = split_root_prefix(selector)? {
            // The literal @filename compatibility rule only applies to file paths.
            self.resolve_named_root(name)?;
        }
        if !looks_like_path {
            return Err(Error::InvalidInput {
                message: format!(
                    "Filesystem root `{selector}` is not configured. Available roots: {}. Use list_roots for paths, or pass `.` / an absolute path inside a configured root",
                    self.list()
                        .into_iter()
                        .map(|r| r.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
        }

        let resolved = self.resolve(selector)?;
        if !resolved.path.is_dir() {
            return Err(Error::InvalidInput {
                message: format!(
                    "Root selector `{selector}` resolves to {}, which is not a directory",
                    resolved.path.display()
                ),
            });
        }
        Ok(resolved)
    }

    /// Resolve a user-facing path and confine it to the selected root.
    pub fn resolve(&self, input: &str) -> Result<ResolvedRootPath> {
        let selected = self.select(input)?;
        let resolved = canonicalize_with_missing(&selected.candidate, &selected.root_path)?;
        let relative_path = resolved
            .strip_prefix(&selected.root_path)
            .map_err(|_| Error::path_traversal(resolved.clone()))?
            .to_path_buf();

        Ok(ResolvedRootPath {
            root_name: selected.root_name,
            root_path: selected.root_path,
            path: resolved,
            relative_path,
            is_default: selected.is_default,
            has_multiple_roots: selected.has_multiple_roots,
        })
    }

    /// Resolve a directory entry without following its final component.
    pub fn resolve_entry(&self, input: &str) -> Result<ResolvedRootPath> {
        let selected = self.select(input)?;
        if selected.candidate == selected.root_path {
            return Err(Error::InvalidInput {
                message: format!("Path does not name a directory entry: {input}"),
            });
        }
        let file_name = selected
            .candidate
            .file_name()
            .ok_or_else(|| Error::InvalidInput {
                message: format!("Path does not name a directory entry: {input}"),
            })?
            .to_os_string();
        let parent = selected
            .candidate
            .parent()
            .ok_or_else(|| Error::InvalidInput {
                message: format!("Path has no parent directory: {input}"),
            })?;
        let resolved_parent = canonicalize_with_missing(parent, &selected.root_path)?;
        let resolved = resolved_parent.join(file_name);
        let relative_path = resolved
            .strip_prefix(&selected.root_path)
            .map_err(|_| Error::path_traversal(resolved.clone()))?
            .to_path_buf();

        Ok(ResolvedRootPath {
            root_name: selected.root_name,
            root_path: selected.root_path,
            path: resolved,
            relative_path,
            is_default: selected.is_default,
            has_multiple_roots: selected.has_multiple_roots,
        })
    }

    fn select(&self, input: &str) -> Result<SelectedRootPath> {
        let state = self
            .inner
            .read()
            .map_err(|error| Error::Other(format!("Root registry lock poisoned: {error}")))?;

        let (root_name, raw_path, had_prefix) = match split_root_prefix(input)? {
            Some((name, relative)) => {
                if !state.roots.contains_key(name) {
                    // Preserve single-root behavior for legitimate file
                    // names that begin with `@`. Multi-root configurations
                    // reserve the prefix so misspelled aliases fail closed.
                    if state.roots.len() == 1 {
                        (state.default_root.clone(), PathBuf::from(input), false)
                    } else {
                        let available = state
                            .roots
                            .keys()
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .join(", ");
                        return Err(Error::InvalidInput {
                            message: format!(
                                "Unknown filesystem root `{name}`. Available roots: {available}"
                            ),
                        });
                    }
                } else {
                    (name.to_string(), PathBuf::from(relative), true)
                }
            }
            None => (state.default_root.clone(), PathBuf::from(input), false),
        };

        let root_path =
            state
                .roots
                .get(&root_name)
                .cloned()
                .ok_or_else(|| Error::InvalidInput {
                    message: format!("Filesystem root `{root_name}` is not configured"),
                })?;
        let has_multiple_roots = state.roots.len() > 1;
        drop(state);

        let candidate = if raw_path.is_absolute() {
            raw_path.clone()
        } else if raw_path.as_os_str().is_empty() {
            root_path.clone()
        } else {
            root_path.join(&raw_path)
        };
        let normalized = normalize_path(&candidate);

        // Absolute paths must select their containing root. Compare canonical
        // paths so aliases such as macOS `/var` -> `/private/var` and explicit
        // symlinks still select the intended configured root.
        let (selected_name, selected_root, candidate) = if had_prefix {
            (root_name, root_path, normalized)
        } else if raw_path.is_absolute() {
            let canonical = canonicalize_with_missing_unconfined(&normalized)?;
            let state = self
                .inner
                .read()
                .map_err(|error| Error::Other(format!("Root registry lock poisoned: {error}")))?;
            let selected = state
                .roots
                .iter()
                .filter(|(_, root)| canonical.starts_with(root))
                .max_by_key(|(_, root)| root.components().count())
                .map(|(name, root)| (name.clone(), root.clone()));
            let (name, root) = selected.ok_or_else(|| Error::path_traversal(canonical.clone()))?;
            (name, root, canonical)
        } else {
            (root_name, root_path, normalized)
        };

        if !candidate.starts_with(&selected_root) {
            return Err(Error::path_traversal(candidate));
        }

        let is_default = selected_name == self.default_root;
        Ok(SelectedRootPath {
            root_name: selected_name,
            root_path: selected_root,
            candidate,
            is_default,
            has_multiple_roots,
        })
    }

    /// Produce the canonical tool-facing path for a root-relative entry.
    pub fn qualify(&self, root_name: &str, relative: &Path) -> Result<String> {
        let state = self
            .inner
            .read()
            .map_err(|error| Error::Other(format!("Root registry lock poisoned: {error}")))?;
        if !state.roots.contains_key(root_name) {
            return Err(Error::InvalidInput {
                message: format!("Filesystem root `{root_name}` is not configured"),
            });
        }
        Ok(format_qualified_path(
            root_name,
            relative,
            root_name == state.default_root,
            state.roots.len() > 1,
        ))
    }

    /// Validate a name that is about to be shown in an approval prompt.
    pub(crate) fn validate_new_root_name(&self, name: &str) -> Result<()> {
        validate_root_name(name).map_err(|message| Error::InvalidInput { message })?;
        let state = self
            .inner
            .read()
            .map_err(|error| Error::Other(format!("Root registry lock poisoned: {error}")))?;
        if state.roots.contains_key(name) {
            return Err(Error::InvalidInput {
                message: format!("Filesystem root `{name}` is already configured"),
            });
        }
        Ok(())
    }

    /// Canonicalize a prospective root so approval UIs can show the actual
    /// directory that will be exposed.
    pub(crate) fn canonicalize_directory(name: &str, path: &Path) -> Result<PathBuf> {
        canonicalize_root_directory(name, path)
    }
}

fn format_qualified_path(
    root_name: &str,
    relative: &Path,
    is_default: bool,
    has_multiple_roots: bool,
) -> String {
    let relative = relative
        .iter()
        .map(|component| component.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    if !has_multiple_roots {
        return relative;
    }
    if relative.is_empty() {
        return if is_default {
            String::new()
        } else {
            format!("@{root_name}")
        };
    }
    if is_default && !relative.starts_with('@') {
        return relative;
    }
    format!("@{root_name}/{relative}")
}

#[derive(Debug)]
struct SelectedRootPath {
    root_name: String,
    root_path: PathBuf,
    candidate: PathBuf,
    is_default: bool,
    has_multiple_roots: bool,
}

pub(crate) fn validate_root_name(name: &str) -> std::result::Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err("Root names must contain 1-64 characters".to_string());
    }
    if name == "." || name == ".." {
        return Err(format!("Root name `{name}` is reserved"));
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err(format!(
            "Root name `{name}` may contain only ASCII letters, digits, '.', '_' and '-'"
        ));
    }
    Ok(())
}

fn canonicalize_root_directory(name: &str, path: &Path) -> Result<PathBuf> {
    let canonical = path.canonicalize().map_err(|error| {
        Error::Other(format!(
            "Filesystem root `{name}` at {} is not accessible: {error}",
            path.display()
        ))
    })?;
    if !canonical.is_dir() {
        return Err(Error::InvalidInput {
            message: format!(
                "Filesystem root `{name}` is not a directory: {}",
                canonical.display()
            ),
        });
    }
    Ok(canonical)
}

/// Split `@name/path`, `@name:path`, or bare `@name`. The first separator is
/// whichever of `:`, `/`, or `\` appears first.
fn split_root_prefix(input: &str) -> Result<Option<(&str, &str)>> {
    let Some(rest) = input.strip_prefix('@') else {
        return Ok(None);
    };
    if rest.is_empty() {
        return Err(Error::InvalidInput {
            message: "Root path prefix `@` is missing a root name".to_string(),
        });
    }

    let separator = rest
        .char_indices()
        .find(|(_, ch)| matches!(ch, ':' | '/' | '\\'))
        .map(|(index, _)| index);
    let (name, relative) = match separator {
        Some(index) => (&rest[..index], &rest[index + 1..]),
        None => (rest, ""),
    };
    if name.is_empty() {
        return Err(Error::InvalidInput {
            message: format!("Root path `{input}` is missing a root name"),
        });
    }
    validate_root_name(name).map_err(|message| Error::InvalidInput { message })?;
    Ok(Some((name, relative)))
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(Component::RootDir),
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            Component::Normal(name) => normalized.push(name),
        }
    }
    normalized
}

/// Canonicalize the longest existing ancestor and reattach the missing
/// suffix. Rejects broken symlinks so a later write cannot follow them out of
/// the root.
pub(crate) fn canonicalize_with_missing(path: &Path, root: &Path) -> Result<PathBuf> {
    let canonical = canonicalize_with_missing_unconfined(path)?;
    if canonical.starts_with(root) {
        return Ok(canonical);
    }
    Err(Error::path_traversal(canonical))
}

fn canonicalize_with_missing_unconfined(path: &Path) -> Result<PathBuf> {
    let mut ancestor = path.to_path_buf();
    let mut suffix = Vec::new();

    loop {
        match ancestor.canonicalize() {
            Ok(mut canonical) => {
                for component in suffix.iter().rev() {
                    canonical.push(component);
                }
                return Ok(canonical);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if ancestor
                    .symlink_metadata()
                    .map(|metadata| metadata.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    return Err(Error::path_traversal(path.to_path_buf()));
                }

                let Some(name) = ancestor.file_name() else {
                    return Err(Error::path_traversal(path.to_path_buf()));
                };
                suffix.push(name.to_os_string());
                if !ancestor.pop() {
                    return Err(Error::path_traversal(path.to_path_buf()));
                }
            }
            Err(error) => return Err(Error::io(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_name_equals_path_with_equals_in_path() {
        let parsed = NamedRoot::parse_spec("frontend=/tmp/a=b").unwrap();
        assert_eq!(parsed.name, "frontend");
        assert_eq!(parsed.path, PathBuf::from("/tmp/a=b"));
    }

    #[test]
    fn resolves_default_and_named_roots() {
        let first = TempDir::new().unwrap();
        let second = TempDir::new().unwrap();
        std::fs::write(first.path().join("same.txt"), "first").unwrap();
        std::fs::write(second.path().join("same.txt"), "second").unwrap();
        let resolver = RootResolver::new(
            vec![
                NamedRoot::new("frontend", first.path()),
                NamedRoot::new("backend", second.path()),
            ],
            None,
        )
        .unwrap();

        assert_eq!(
            resolver.resolve("same.txt").unwrap().path,
            first.path().join("same.txt").canonicalize().unwrap()
        );
        assert_eq!(
            resolver.resolve("@backend/same.txt").unwrap().path,
            second.path().join("same.txt").canonicalize().unwrap()
        );
        assert_eq!(
            resolver
                .resolve("@backend/same.txt")
                .unwrap()
                .qualified_path(),
            "@backend/same.txt"
        );
    }

    #[test]
    fn rejects_traversal_and_unknown_roots() {
        let root = TempDir::new().unwrap();
        let other = TempDir::new().unwrap();
        let resolver = RootResolver::new(
            vec![
                NamedRoot::new("workspace", root.path()),
                NamedRoot::new("other", other.path()),
            ],
            None,
        )
        .unwrap();
        assert!(resolver.resolve("../outside").is_err());
        assert!(resolver.resolve("@missing/file").is_err());
    }

    #[test]
    fn absolute_paths_select_the_most_specific_nested_root() {
        let parent = TempDir::new().unwrap();
        let child = parent.path().join("child");
        std::fs::create_dir(&child).unwrap();
        std::fs::write(child.join("file.txt"), "child").unwrap();
        let resolver = RootResolver::new(
            vec![
                NamedRoot::new("parent", parent.path()),
                NamedRoot::new("child", &child),
            ],
            None,
        )
        .unwrap();

        let resolved = resolver
            .resolve(child.join("file.txt").to_str().unwrap())
            .unwrap();
        assert_eq!(resolved.root_name, "child");
        assert_eq!(resolved.qualified_path(), "@child/file.txt");
    }

    #[test]
    fn single_root_preserves_at_prefixed_file_names() {
        let root = TempDir::new().unwrap();
        std::fs::create_dir(root.path().join("@notes")).unwrap();
        std::fs::write(root.path().join("@notes/todo.txt"), "todo").unwrap();
        let resolver = RootResolver::single(root.path());
        let resolved = resolver.resolve("@notes/todo.txt").unwrap();
        assert_eq!(
            resolved.path,
            root.path().join("@notes/todo.txt").canonicalize().unwrap()
        );
        assert_eq!(resolved.qualified_path(), "@notes/todo.txt");
    }

    #[test]
    fn named_root_lookup_is_strict_in_single_root_mode() {
        let root = TempDir::new().unwrap();
        let resolver = RootResolver::single(root.path());
        assert_eq!(
            resolver.resolve_named_root("workspace").unwrap().path,
            root.path().canonicalize().unwrap()
        );
        assert!(resolver.resolve_named_root("misspelled").is_err());
    }

    #[test]
    fn root_selectors_accept_dot_absolute_paths_and_subdirectories() {
        let root = TempDir::new().unwrap();
        std::fs::create_dir(root.path().join("nested")).unwrap();
        let resolver = RootResolver::single(root.path());
        let canonical = root.path().canonicalize().unwrap();

        let dot = resolver.resolve_root_selector(".").unwrap();
        assert_eq!(dot.path, canonical);

        let absolute = resolver
            .resolve_root_selector(root.path().to_str().unwrap())
            .unwrap();
        assert_eq!(absolute.path, canonical);

        let nested = resolver
            .resolve_root_selector(root.path().join("nested").to_str().unwrap())
            .unwrap();
        assert_eq!(nested.root_path, canonical);
        assert_eq!(nested.relative_path, Path::new("nested"));

        let error = resolver
            .resolve_root_selector("misspelled")
            .unwrap_err()
            .to_string();
        assert!(error.contains("list_roots"), "{error}");
    }

    #[test]
    fn default_root_at_prefixed_paths_are_unambiguous_in_multi_root_mode() {
        let frontend = TempDir::new().unwrap();
        let backend = TempDir::new().unwrap();
        std::fs::create_dir(frontend.path().join("@backend")).unwrap();
        std::fs::write(frontend.path().join("@backend/secret.txt"), "frontend").unwrap();
        let resolver = RootResolver::new(
            vec![
                NamedRoot::new("frontend", frontend.path()),
                NamedRoot::new("backend", backend.path()),
            ],
            None,
        )
        .unwrap();

        let qualified = resolver
            .qualify("frontend", Path::new("@backend/secret.txt"))
            .unwrap();
        assert_eq!(qualified, "@frontend/@backend/secret.txt");
        let resolved = resolver.resolve(&qualified).unwrap();
        assert_eq!(resolved.root_name, "frontend");
        assert_eq!(resolved.qualified_path(), qualified);
        assert_eq!(
            resolved.path,
            frontend
                .path()
                .join("@backend/secret.txt")
                .canonicalize()
                .unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape_for_new_files() {
        let root = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();
        let resolver = RootResolver::single(root.path());
        assert!(resolver.resolve("escape/new.txt").is_err());
        assert_eq!(
            resolver.resolve_entry("escape").unwrap().path,
            root.path().canonicalize().unwrap().join("escape")
        );
    }

    #[cfg(unix)]
    #[test]
    fn approved_root_must_not_change_before_insertion() {
        let workspace = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        let approved_dir = workspace.path().join("approved");
        std::fs::create_dir(&approved_dir).unwrap();
        let approved = approved_dir.canonicalize().unwrap();
        let resolver = RootResolver::single(workspace.path());

        std::fs::rename(&approved_dir, workspace.path().join("moved")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &approved_dir).unwrap();

        let error = resolver
            .add_approved("docs".to_string(), &approved)
            .unwrap_err()
            .to_string();
        assert!(error.contains("changed after approval"), "{error}");
        assert!(resolver.resolve_named_root("docs").is_err());
    }
}
