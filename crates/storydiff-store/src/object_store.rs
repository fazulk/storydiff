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

fn validate_key(key: &str) -> Result<(), StoreError> {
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

    pub fn path(&self, key: &str) -> Result<PathBuf, StoreError> {
        validate_key(key)?;
        Ok(self.root.join(key))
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
        let path = self.path(key)?;
        Self::blocking(key, move || match fs::read(path) {
            Ok(bytes) => Ok(Some(Bytes::from(bytes))),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        })
        .await
    }

    async fn put_new(&self, key: &str, bytes: Bytes) -> Result<PutOutcome, StoreError> {
        let dest = self.path(key)?;
        let tmp_dir = self.root.join(TMP_DIR);
        Self::blocking(key, move || put_new_blocking(&tmp_dir, &dest, &bytes)).await
    }

    async fn exists(&self, key: &str) -> Result<bool, StoreError> {
        let path = self.path(key)?;
        Self::blocking(key, move || path.try_exists()).await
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

fn put_new_blocking(tmp_dir: &Path, dest: &Path, bytes: &[u8]) -> io::Result<PutOutcome> {
    fs::create_dir_all(tmp_dir)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = tmp_dir.join(format!("{}.tmp", Ulid::new()));
    let linked = write_synced(&tmp, bytes).and_then(|()| fs::hard_link(&tmp, dest));
    // A leftover temp file is harmless: it is never listed and never linked again.
    let _ = fs::remove_file(&tmp);
    match linked {
        Ok(()) => {
            if let Some(parent) = dest.parent() {
                File::open(parent)?.sync_all()?;
            }
            Ok(PutOutcome::Created)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(PutOutcome::AlreadyExists),
        Err(e) => Err(e),
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn list_blocking(root: &Path, prefix: String) -> io::Result<Vec<String>> {
    let mut keys = Vec::new();
    let mut pending = vec![prefix];
    while let Some(dir_key) = pending.pop() {
        let entries = match fs::read_dir(root.join(&dir_key)) {
            Ok(entries) => entries,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                continue;
            }
            Err(e) => return Err(e),
        };
        for entry in entries {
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
            if entry.file_type()?.is_dir() {
                pending.push(key);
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
