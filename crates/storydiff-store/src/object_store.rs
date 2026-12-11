use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use bytes::Bytes;
use ulid::Ulid;

use crate::StoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    Created,
    AlreadyExists,
}

/// Key-addressed storage where an object, once written, never changes.
///
/// Keys are relative `/`-separated paths. `list` takes a prefix that ends on a segment
/// boundary (`builds/<id>`, not `builds/01H`) and returns full keys in ascending order.
#[async_trait]
pub trait ObjectStore: Send + Sync {
    async fn get(&self, key: &str) -> Result<Option<Bytes>, StoreError>;
    /// Writes `bytes` under `key` only when nothing is there yet. Never overwrites.
    async fn put_new(&self, key: &str, bytes: Bytes) -> Result<PutOutcome, StoreError>;
    async fn exists(&self, key: &str) -> Result<bool, StoreError>;
    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError>;
}

const TMP_DIR: &str = ".tmp";

pub(crate) fn validate_key(key: &str) -> Result<(), StoreError> {
    let valid = !key.is_empty()
        && key.split('/').enumerate().all(|(i, segment)| {
            !matches!(segment, "" | "." | "..")
                && !(i == 0 && segment == TMP_DIR)
                && !segment.contains(['\\', '\0'])
        });
    if valid {
        Ok(())
    } else {
        Err(StoreError::InvalidKey(key.to_owned()))
    }
}

/// A local directory store. Writes stage in `<root>/.tmp` and appear by hard link, so a
/// crash leaves at most an orphan temp file and never a partial object.
///
/// The root may itself be a symlink, but nothing below it may be: every operation refuses a
/// symlinked directory or object with `PermissionDenied`, so a planted link cannot point reads
/// or writes outside the store.
#[derive(Debug, Clone)]
pub struct FsObjectStore {
    root: PathBuf,
}

impl FsObjectStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    async fn blocking<T: Send + 'static>(
        key: &str,
        work: impl FnOnce() -> io::Result<T> + Send + 'static,
    ) -> Result<T, StoreError> {
        tokio::task::spawn_blocking(work)
            .await
            .unwrap_or_else(|join| Err(io::Error::other(join)))
            .map_err(|source| StoreError::Io {
                key: key.to_owned(),
                source,
            })
    }
}

#[async_trait]
impl ObjectStore for FsObjectStore {
    async fn get(&self, key: &str) -> Result<Option<Bytes>, StoreError> {
        validate_key(key)?;
        let (root, rel) = (self.root.clone(), key.to_owned());
        Self::blocking(key, move || {
            let Some(path) = read_path(&root, &rel)? else {
                return Ok(None);
            };
            match fs::read(path) {
                Ok(bytes) => Ok(Some(Bytes::from(bytes))),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        })
        .await
    }

    async fn put_new(&self, key: &str, bytes: Bytes) -> Result<PutOutcome, StoreError> {
        validate_key(key)?;
        let (root, rel) = (self.root.clone(), key.to_owned());
        Self::blocking(key, move || put_new_blocking(&root, &rel, &bytes)).await
    }

    async fn exists(&self, key: &str) -> Result<bool, StoreError> {
        validate_key(key)?;
        let (root, rel) = (self.root.clone(), key.to_owned());
        Self::blocking(key, move || match read_path(&root, &rel)? {
            Some(path) => path.try_exists(),
            None => Ok(false),
        })
        .await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        let prefix = prefix.trim_end_matches('/').to_owned();
        if !prefix.is_empty() {
            validate_key(&prefix)?;
        }
        let root = self.root.clone();
        let key = prefix.clone();
        Self::blocking(&key, move || list_blocking(&root, prefix)).await
    }
}

fn symlink_refused(path: &Path) -> io::Error {
    io::Error::new(
        ErrorKind::PermissionDenied,
        format!("refusing symlink inside the store at {}", path.display()),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Walk {
    Read,
    Create,
}

/// Whether `path` is a real directory, creating it when missing under `Walk::Create`. A symlink
/// is an error either way, and so is a non-directory under `Walk::Create`.
fn real_dir(path: &Path, walk: Walk) -> io::Result<bool> {
    loop {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(symlink_refused(path)),
            Ok(meta) if meta.is_dir() => return Ok(true),
            Ok(_) if walk == Walk::Read => return Ok(false),
            Ok(_) => {
                return Err(io::Error::new(
                    ErrorKind::NotADirectory,
                    format!("{} is not a directory", path.display()),
                ));
            }
            Err(e) if e.kind() == ErrorKind::NotFound && walk == Walk::Read => return Ok(false),
            Err(e) if e.kind() == ErrorKind::NotFound => match fs::create_dir(path) {
                Ok(()) => return Ok(true),
                // Lost a race with another writer; inspect what it made.
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            },
            Err(e) => return Err(e),
        }
    }
}

/// The canonical store root, created first under `Walk::Create`.
fn canonical_root(root: &Path, walk: Walk) -> io::Result<Option<PathBuf>> {
    if walk == Walk::Create {
        fs::create_dir_all(root)?;
    }
    match fs::canonicalize(root) {
        Ok(path) => Ok(Some(path)),
        Err(e) if e.kind() == ErrorKind::NotFound && walk == Walk::Read => Ok(None),
        Err(e) => Err(e),
    }
}

/// Resolves a validated key below the canonical `root` through real directories only, rejecting
/// a symlinked final component. `None` means a directory on the way is missing (`Walk::Read`).
fn contained(root: &Path, key: &str, walk: Walk) -> io::Result<Option<PathBuf>> {
    let mut path = root.to_path_buf();
    let mut segments = key.split('/').peekable();
    while let Some(segment) = segments.next() {
        path.push(segment);
        if segments.peek().is_none() {
            break;
        }
        if !real_dir(&path, walk)? {
            return Ok(None);
        }
    }
    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(symlink_refused(&path));
    }
    let parent = path.parent().map(fs::canonicalize).transpose()?;
    if !parent.is_some_and(|p| p.starts_with(root)) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("{} resolves outside the store", path.display()),
        ));
    }
    Ok(Some(path))
}

/// The object path for `key` below the canonical store root, or `None` when absent.
fn read_path(root: &Path, key: &str) -> io::Result<Option<PathBuf>> {
    match canonical_root(root, Walk::Read)? {
        Some(root) => contained(&root, key, Walk::Read),
        None => Ok(None),
    }
}

fn put_new_blocking(root: &Path, key: &str, bytes: &[u8]) -> io::Result<PutOutcome> {
    let root = canonical_root(root, Walk::Create)?.expect("Walk::Create makes the root");
    let tmp_dir = root.join(TMP_DIR);
    real_dir(&tmp_dir, Walk::Create)?;
    let dest = contained(&root, key, Walk::Create)?.expect("Walk::Create makes every directory");
    let tmp = tmp_dir.join(format!("{}.tmp", Ulid::new()));
    let linked = write_synced(&tmp, bytes).and_then(|()| fs::hard_link(&tmp, &dest));
    // A leftover temp file is harmless: it is never listed and never linked again.
    let _ = fs::remove_file(&tmp);
    match linked {
        Ok(()) => {
            if let Some(parent) = dest.parent() {
                File::open(parent)?.sync_all()?;
            }
            Ok(PutOutcome::Created)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(&dest)?.file_type().is_symlink() {
                return Err(symlink_refused(&dest));
            }
            Ok(PutOutcome::AlreadyExists)
        }
        Err(e) => Err(e),
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn list_blocking(root: &Path, prefix: String) -> io::Result<Vec<String>> {
    let base = if prefix.is_empty() {
        canonical_root(root, Walk::Read)?
    } else {
        read_path(root, &prefix)?
    };
    let Some(base) = base else {
        return Ok(Vec::new());
    };
    if !real_dir(&base, Walk::Read)? {
        return Ok(Vec::new());
    }
    let mut keys = Vec::new();
    let mut pending = vec![(base, prefix)];
    while let Some((dir, dir_key)) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let key = if dir_key.is_empty() {
                name
            } else {
                format!("{dir_key}/{name}")
            };
            if key == TMP_DIR {
                continue;
            }
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                return Err(symlink_refused(&entry.path()));
            } else if file_type.is_dir() {
                pending.push((entry.path(), key));
            } else {
                keys.push(key);
            }
        }
    }
    keys.sort_unstable();
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[tokio::test]
    async fn put_new_creates_once_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsObjectStore::new(dir.path());
        let first = store.put_new("a/b.txt", Bytes::from_static(b"one")).await;
        let second = store.put_new("a/b.txt", Bytes::from_static(b"two")).await;
        assert_eq!(first.unwrap(), PutOutcome::Created);
        assert_eq!(second.unwrap(), PutOutcome::AlreadyExists);
        assert_eq!(store.get("a/b.txt").await.unwrap().unwrap(), "one");
        assert!(store.exists("a/b.txt").await.unwrap());
        assert!(!store.exists("a/c.txt").await.unwrap());
        assert_eq!(store.get("a/c.txt").await.unwrap(), None);
        let staged: Vec<_> = fs::read_dir(dir.path().join(TMP_DIR)).unwrap().collect();
        assert!(staged.is_empty(), "temp files left behind: {staged:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn racing_put_new_has_exactly_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(FsObjectStore::new(dir.path()));
        let tasks: Vec<_> = (0..32u8)
            .map(|i| {
                let store = Arc::clone(&store);
                tokio::spawn(
                    async move { store.put_new("race/key", Bytes::from(vec![i; 64])).await },
                )
            })
            .collect();
        let mut created = 0;
        for task in tasks {
            created += usize::from(task.await.unwrap().unwrap() == PutOutcome::Created);
        }
        assert_eq!(created, 1);
        let stored = store.get("race/key").await.unwrap().unwrap();
        assert!(stored.len() == 64 && stored.iter().all(|b| *b == stored[0]));
    }

    #[tokio::test]
    async fn rejects_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsObjectStore::new(dir.path().join("root"));
        for bad in [
            "",
            "../escape",
            "a/../../b",
            "/abs",
            "a//b",
            "a/./b",
            "a\\b",
            "a/",
            ".tmp/x",
            "a\0b",
        ] {
            assert!(
                matches!(
                    store.put_new(bad, Bytes::from_static(b"x")).await,
                    Err(StoreError::InvalidKey(_))
                ),
                "accepted {bad:?}"
            );
            assert!(matches!(
                store.get(bad).await,
                Err(StoreError::InvalidKey(_))
            ));
        }
        assert!(matches!(
            store.list("../x").await,
            Err(StoreError::InvalidKey(_))
        ));
        assert!(!dir.path().join("escape").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn refuses_symlinks_inside_the_root() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(outside.join("x")).unwrap();
        fs::write(outside.join("secret"), b"secret").unwrap();
        fs::write(outside.join("x/1"), b"secret").unwrap();
        let root = dir.path().join("root");
        let store = FsObjectStore::new(&root);
        store
            .put_new("ok", Bytes::from_static(b"ok"))
            .await
            .unwrap();
        symlink(&outside, root.join("blobs")).unwrap();
        symlink(outside.join("secret"), root.join("leak")).unwrap();

        fn refused<T>(r: Result<T, StoreError>) -> bool {
            matches!(r, Err(StoreError::Io { source, .. }) if source.kind() == ErrorKind::PermissionDenied)
        }
        for key in ["blobs/secret", "blobs/x/1", "leak"] {
            assert!(refused(store.get(key).await), "get {key}");
            assert!(refused(store.exists(key).await), "exists {key}");
            assert!(
                refused(store.put_new(key, Bytes::from_static(b"w")).await),
                "put_new {key}"
            );
        }
        assert!(refused(
            store.put_new("blobs/new", Bytes::from_static(b"w")).await
        ));
        assert!(!outside.join("new").exists());
        assert!(refused(store.list("blobs").await));
        assert!(refused(store.list("").await));
        assert_eq!(fs::read(outside.join("secret")).unwrap(), b"secret");

        fs::remove_file(root.join("blobs")).unwrap();
        fs::remove_file(root.join("leak")).unwrap();
        fs::remove_dir(root.join(TMP_DIR)).unwrap();
        symlink(&outside, root.join(TMP_DIR)).unwrap();
        assert!(refused(
            store.put_new("fresh", Bytes::from_static(b"w")).await
        ));
        assert_eq!(store.get("ok").await.unwrap().unwrap(), "ok");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlinked_root_is_followed_once() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("real")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("link")).unwrap();
        let store = FsObjectStore::new(dir.path().join("link"));
        store
            .put_new("a/b", Bytes::from_static(b"x"))
            .await
            .unwrap();
        assert_eq!(store.get("a/b").await.unwrap().unwrap(), "x");
        assert_eq!(store.list("").await.unwrap(), ["a/b"]);
        assert!(dir.path().join("real/a/b").exists());
    }

    #[tokio::test]
    async fn list_returns_sorted_keys_under_prefix_and_hides_staging() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsObjectStore::new(dir.path());
        for key in ["b/2", "a/x/1", "b/1", "a/0", "c"] {
            store.put_new(key, Bytes::from_static(b"")).await.unwrap();
        }
        fs::write(dir.path().join(TMP_DIR).join("orphan.tmp"), b"junk").unwrap();
        assert_eq!(
            store.list("").await.unwrap(),
            ["a/0", "a/x/1", "b/1", "b/2", "c"]
        );
        assert_eq!(store.list("a").await.unwrap(), ["a/0", "a/x/1"]);
        assert_eq!(store.list("b/").await.unwrap(), ["b/1", "b/2"]);
        assert!(store.list("missing").await.unwrap().is_empty());
        assert!(store.list("c").await.unwrap().is_empty());
    }
}
