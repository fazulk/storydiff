use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use serde::Serialize;
use serde::de::DeserializeOwned;
use storydiff_core::{
    BlobId, BuildHeader, BuildId, BuildStatus, BuildSummary, CompareConfigHash, DiffRecord, Digest,
    EnvFingerprint, EventId, GitInfo, ImageRef, PixelHash, Rect, ReviewEvent, SCHEMA_VERSION,
    ShardResult, SnapshotKey, SnapshotResult, StoreMeta, build_status, compute_summary,
    duplicate_snapshot_keys, effective_baseline,
};

use crate::StoreError;
use crate::git::GitHistory;
use crate::object_store::{FsObjectStore, ObjectStore, PutOutcome};
use crate::s3::{S3Config, S3ObjectStore};

pub(crate) const STORE_META_KEY: &str = "store.json";
pub(crate) const FORMAT: u32 = 1;
const ANCESTOR_LIMIT: usize = 200;

pub(crate) const HEADER: &str = "header.json";
pub(crate) const SUMMARY: &str = "summary.json";
pub(crate) const DIFF_RESULT: &str = "result.json";
pub(crate) const DIFF_MASK: &str = "mask.png";
pub(crate) const DIFF_OVERLAY: &str = "overlay.png";

pub(crate) fn blob_id_of(png: &[u8]) -> BlobId {
    BlobId(Digest::from_bytes(*blake3::hash(png).as_bytes()))
}

pub(crate) fn check_meta(meta: &StoreMeta) -> Result<(), StoreError> {
    if meta.format == FORMAT {
        Ok(())
    } else {
        Err(StoreError::UnsupportedFormat(meta.format))
    }
}

pub(crate) fn diff_dir(base: PixelHash, head: PixelHash, cfg: CompareConfigHash) -> String {
    format!("diffs/{base}-{head}-{cfg}")
}

pub(crate) fn review_dir(build: &BuildId) -> String {
    format!("reviews/{build}")
}

pub(crate) fn review_key(build: &BuildId, event: &EventId) -> String {
    format!("{}/{event}.json", review_dir(build))
}

fn commit_index(sha: &str) -> String {
    format!("index/commits/{sha}")
}

fn build_file(id: &BuildId, file: &str) -> String {
    format!("builds/{id}/{file}")
}

pub(crate) fn shard_file(index: u32, count: u32) -> String {
    format!("{index}-of-{count}.json")
}

fn branch_index(branch: &str) -> String {
    format!("index/branches/{}", URL_SAFE_NO_PAD.encode(branch))
}

pub(crate) fn parse_json<T: DeserializeOwned>(key: &str, bytes: &[u8]) -> Result<T, StoreError> {
    serde_json::from_slice(bytes).map_err(|source| StoreError::Corrupt {
        key: key.to_owned(),
        source,
    })
}

/// Which build supplies the baseline images for a new build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaselineSelector {
    /// Nearest first-parent ancestor commit with a complete build, else the current branch.
    Auto,
    None,
    Build(BuildId),
    Branch(String),
}

/// Baseline images derived from one complete build's rows and its review events.
#[derive(Debug, Clone, PartialEq)]
pub struct BaselineView {
    pub build: BuildId,
    pub env: EnvFingerprint,
    pub images: BTreeMap<SnapshotKey, ImageRef>,
    /// Ignore rects captured with each baseline image; keys without rects are absent.
    pub ignore_rects: BTreeMap<SnapshotKey, Vec<Rect>>,
    /// The review events folded into `images`, sorted.
    pub review_ids: Vec<EventId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CachedDiff {
    pub record: DiffRecord,
    pub mask_key: String,
    pub overlay_key: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoadedBuild {
    pub header: BuildHeader,
    /// Present shards in index order.
    pub shards: Vec<ShardResult>,
    /// Every row of the present shards, sorted by key.
    pub rows: Vec<SnapshotResult>,
    /// The finalized summary. `None` until every shard is written and `finalize` ran.
    pub summary: Option<BuildSummary>,
    /// Sorted by event id.
    pub reviews: Vec<ReviewEvent>,
    pub status: BuildStatus,
}

impl LoadedBuild {
    /// The finalized summary, or counts over the shards present so far.
    pub fn summary_or_computed(&self) -> BuildSummary {
        self.summary
            .clone()
            .unwrap_or_else(|| compute_summary(&self.header, &self.shards, false, 0))
    }
}

/// The storydiff repository over any create-only backend.
///
/// A build is complete once its `summary.json` exists, which `finalize` writes only when no
/// shard is missing.
#[derive(Clone)]
pub struct Store {
    pub(crate) backend: Arc<dyn ObjectStore>,
}

impl Store {
    /// Opens the store in `backend`, initializing it when `store.json` is missing.
    pub async fn open(backend: Arc<dyn ObjectStore>) -> Result<Self, StoreError> {
        if let Some(store) = Self::open_existing(Arc::clone(&backend)).await? {
            return Ok(store);
        }
        let store = Self { backend };
        let meta = StoreMeta {
            schema: SCHEMA_VERSION,
            format: FORMAT,
        };
        store.put_json_once(STORE_META_KEY, &meta).await?;
        Ok(store)
    }

    /// Opens the store in `backend` without writing anything; `None` when it has no `store.json`.
    pub async fn open_existing(backend: Arc<dyn ObjectStore>) -> Result<Option<Self>, StoreError> {
        let store = Self { backend };
        match store.get_json::<StoreMeta>(STORE_META_KEY).await? {
            Some(meta) => check_meta(&meta).map(|()| Some(store)),
            None => Ok(None),
        }
    }

    pub async fn open_fs(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        Self::open(Arc::new(FsObjectStore::new(path))).await
    }

    pub async fn open_s3(config: S3Config) -> Result<Self, StoreError> {
        Self::open(Arc::new(S3ObjectStore::new(config)?)).await
    }

    pub fn backend(&self) -> &Arc<dyn ObjectStore> {
        &self.backend
    }

    pub fn blob_key(id: &BlobId) -> String {
        let hex = id.to_string();
        format!("blobs/{}/{hex}.png", &hex[..2])
    }

    pub async fn put_blob(&self, png: Bytes) -> Result<BlobId, StoreError> {
        let id = blob_id_of(&png);
        self.backend.put_new(&Self::blob_key(&id), png).await?;
        Ok(id)
    }

    pub async fn get_blob(&self, id: &BlobId) -> Result<Option<Bytes>, StoreError> {
        self.backend.get(&Self::blob_key(id)).await
    }

    /// Writes the artifacts first and `result.json` last, so its presence means the entry is whole.
    pub async fn put_diff_cache(
        &self,
        record: &DiffRecord,
        mask_png: Bytes,
        overlay_png: Bytes,
    ) -> Result<(), StoreError> {
        let dir = diff_dir(record.base, record.head, record.config_hash);
        let result_key = format!("{dir}/{DIFF_RESULT}");
        let result = encode(&result_key, record)?;
        self.backend
            .put_new(&format!("{dir}/{DIFF_MASK}"), mask_png)
            .await?;
        self.backend
            .put_new(&format!("{dir}/{DIFF_OVERLAY}"), overlay_png)
            .await?;
        // A racing writer of the same comparison may differ in float noise; either entry is valid.
        self.backend.put_new(&result_key, result).await?;
        Ok(())
    }

    pub async fn get_diff_cache(
        &self,
        base: PixelHash,
        head: PixelHash,
        cfg: CompareConfigHash,
    ) -> Result<Option<CachedDiff>, StoreError> {
        let dir = diff_dir(base, head, cfg);
        Ok(self
            .get_json(&format!("{dir}/{DIFF_RESULT}"))
            .await?
            .map(|record| CachedDiff {
                record,
                mask_key: format!("{dir}/{DIFF_MASK}"),
                overlay_key: format!("{dir}/{DIFF_OVERLAY}"),
            }))
    }

    /// Writes the commit, branch, and PR index markers, then the header. Lookups ignore markers
    /// whose build has no header, so a failed attempt is invisible and a retry completes it.
    pub async fn create_build(&self, header: &BuildHeader) -> Result<(), StoreError> {
        let id = header.id;
        let git = &header.git;
        let markers = [
            git.commit.as_deref().map(commit_index),
            git.branch.as_deref().map(branch_index),
            git.pr.map(|pr| format!("index/prs/{pr}")),
        ];
        for dir in markers.into_iter().flatten() {
            self.backend
                .put_new(&format!("{dir}/{id}"), Bytes::new())
                .await?;
        }
        self.put_json_once(&build_file(&id, HEADER), header).await
    }

    pub async fn write_shard(&self, shard: &ShardResult) -> Result<(), StoreError> {
        let header = self.header(&shard.build).await?;
        if shard.count != header.shard_count || shard.index >= shard.count {
            return Err(StoreError::InvalidShard {
                build: shard.build,
                index: shard.index,
                count: shard.count,
            });
        }
        let file = format!("shards/{}", shard_file(shard.index, shard.count));
        self.put_json_once(&build_file(&shard.build, &file), shard)
            .await
    }

    /// Summarizes the present shards and persists the summary only when the build is complete.
    /// A build finalized earlier keeps its first summary. Shards that capture the same key are
    /// rejected, since they would make the baseline ambiguous.
    pub async fn finalize(
        &self,
        build_id: &BuildId,
        env_mismatch: bool,
        duration_ms: u64,
    ) -> Result<BuildSummary, StoreError> {
        let header = self.header(build_id).await?;
        let shards = self.shards(build_id).await?;
        let duplicates = duplicate_snapshot_keys(
            shards
                .iter()
                .filter(|s| s.count == header.shard_count)
                .flat_map(|s| &s.rows),
        );
        if !duplicates.is_empty() {
            return Err(StoreError::DuplicateKeys {
                build: *build_id,
                keys: duplicates,
            });
        }
        let summary = compute_summary(&header, &shards, env_mismatch, duration_ms);
        if !summary.is_complete() {
            return Ok(summary);
        }
        let key = build_file(build_id, SUMMARY);
        match self.backend.put_new(&key, encode(&key, &summary)?).await? {
            PutOutcome::Created => Ok(summary),
            PutOutcome::AlreadyExists => self
                .get_json(&key)
                .await?
                .ok_or(StoreError::IncompleteBuild(*build_id)),
        }
    }

    pub async fn load_build(&self, build_id: &BuildId) -> Result<Option<LoadedBuild>, StoreError> {
        let Some(header) = self
            .get_json::<BuildHeader>(&build_file(build_id, HEADER))
            .await?
        else {
            return Ok(None);
        };
        let summary = self
            .get_json::<BuildSummary>(&build_file(build_id, SUMMARY))
            .await?;
        let shards = self.shards(build_id).await?;
        if summary.is_some() && shards.len() != header.shard_count as usize {
            return Err(StoreError::IncompleteBuild(*build_id));
        }
        let reviews = self.reviews(build_id).await?;
        let mut rows: Vec<SnapshotResult> = shards.iter().flat_map(|s| s.rows.clone()).collect();
        rows.sort_by(|a, b| a.key.cmp(&b.key));
        let status = summary.as_ref().map_or(BuildStatus::Incomplete, |summary| {
            build_status(summary, &rows, &reviews, header.accept_policy)
        });
        Ok(Some(LoadedBuild {
            header,
            shards,
            rows,
            summary,
            reviews,
            status,
        }))
    }

    /// Every build with a header, oldest first.
    pub async fn list_builds(&self) -> Result<Vec<BuildId>, StoreError> {
        let keys = self.backend.list("builds").await?;
        let mut ids: Vec<BuildId> = keys
            .iter()
            .filter_map(|key| match key.split('/').collect::<Vec<_>>()[..] {
                ["builds", id, HEADER] => id.parse().ok(),
                _ => None,
            })
            .collect();
        ids.sort_unstable();
        Ok(ids)
    }

    pub async fn append_review(&self, event: &ReviewEvent) -> Result<(), StoreError> {
        self.header(&event.build).await?;
        self.put_json_once(&review_key(&event.build, &event.id), event)
            .await
    }

    pub async fn reviews(&self, build_id: &BuildId) -> Result<Vec<ReviewEvent>, StoreError> {
        let mut events = self.parse_all::<ReviewEvent>(&review_dir(build_id)).await?;
        events.sort_by_key(|e| e.id);
        Ok(events)
    }

    pub async fn resolve_baseline(
        &self,
        selector: &BaselineSelector,
        git: Option<&dyn GitHistory>,
    ) -> Result<Option<BaselineView>, StoreError> {
        let chosen = match selector {
            BaselineSelector::None => None,
            BaselineSelector::Build(id) => Some(*id),
            BaselineSelector::Branch(name) => self.newest_on_branch(name).await?,
            BaselineSelector::Auto => self.auto_baseline(git).await?,
        };
        match chosen {
            Some(id) => self.baseline_view(id, None).await.map(Some),
            None => Ok(None),
        }
    }

    /// The baseline of build `id` folded with only the pinned review events, so every shard of
    /// a build sees the same baseline even when reviews of `id` arrive mid-run.
    pub async fn resolve_baseline_pinned(
        &self,
        id: &BuildId,
        review_ids: &[EventId],
    ) -> Result<BaselineView, StoreError> {
        self.baseline_view(*id, Some(review_ids)).await
    }

    async fn baseline_view(
        &self,
        id: BuildId,
        pinned: Option<&[EventId]>,
    ) -> Result<BaselineView, StoreError> {
        let build = self
            .load_build(&id)
            .await?
            .ok_or(StoreError::BuildNotFound(id))?;
        if build.summary.is_none() {
            return Err(StoreError::IncompleteBuild(id));
        }
        let reviews = match pinned {
            Some(ids) => {
                let mut fetched = Vec::with_capacity(ids.len());
                for event_id in ids {
                    let event = self
                        .get_json::<ReviewEvent>(&review_key(&id, event_id))
                        .await?
                        .ok_or(StoreError::MissingReview {
                            build: id,
                            event: *event_id,
                        })?;
                    fetched.push(event);
                }
                fetched.sort_by_key(|e| e.id);
                fetched
            }
            None => build.reviews,
        };
        let policy = build.header.accept_policy;
        let mut images = BTreeMap::new();
        let mut ignore_rects = BTreeMap::new();
        for row in &build.rows {
            let Some((img, rects)) = effective_baseline(row, &reviews, policy) else {
                continue;
            };
            if !rects.is_empty() {
                ignore_rects.insert(row.key.clone(), rects.to_vec());
            }
            images.insert(row.key.clone(), img);
        }
        Ok(BaselineView {
            build: id,
            env: build.header.env,
            images,
            ignore_rects,
            review_ids: reviews.iter().map(|e| e.id).collect(),
        })
    }

    async fn auto_baseline(
        &self,
        git: Option<&dyn GitHistory>,
    ) -> Result<Option<BuildId>, StoreError> {
        let Some(git) = git else {
            return Ok(None);
        };
        for sha in git.first_parent_ancestors(ANCESTOR_LIMIT) {
            let on_commit = |git: &GitInfo| git.commit.as_deref() == Some(sha.as_str());
            if let Some(id) = self.newest_complete(&commit_index(&sha), on_commit).await? {
                return Ok(Some(id));
            }
        }
        match git.current_info().branch {
            Some(branch) => self.newest_on_branch(&branch).await,
            None => Ok(None),
        }
    }

    async fn newest_on_branch(&self, branch: &str) -> Result<Option<BuildId>, StoreError> {
        let on_branch = |git: &GitInfo| git.branch.as_deref() == Some(branch);
        self.newest_complete(&branch_index(branch), on_branch).await
    }

    /// Re-checks each candidate's header because index directory names may collide on
    /// case-insensitive filesystems.
    async fn newest_complete(
        &self,
        index_dir: &str,
        indexed: impl Fn(&GitInfo) -> bool,
    ) -> Result<Option<BuildId>, StoreError> {
        let mut ids: Vec<BuildId> = self
            .backend
            .list(index_dir)
            .await?
            .iter()
            .filter_map(|key| key.rsplit('/').next()?.parse().ok())
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        for id in ids {
            if self.backend.exists(&build_file(&id, SUMMARY)).await?
                && indexed(&self.header(&id).await?.git)
            {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    async fn header(&self, build_id: &BuildId) -> Result<BuildHeader, StoreError> {
        self.get_json(&build_file(build_id, HEADER))
            .await?
            .ok_or(StoreError::BuildNotFound(*build_id))
    }

    async fn shards(&self, build_id: &BuildId) -> Result<Vec<ShardResult>, StoreError> {
        let mut shards = self
            .parse_all::<ShardResult>(&build_file(build_id, "shards"))
            .await?;
        shards.sort_by_key(|s| s.index);
        Ok(shards)
    }

    async fn parse_all<T: DeserializeOwned>(&self, prefix: &str) -> Result<Vec<T>, StoreError> {
        let mut out = Vec::new();
        for key in self.backend.list(prefix).await? {
            if let Some(value) = self.get_json(&key).await? {
                out.push(value);
            }
        }
        Ok(out)
    }

    pub(crate) async fn get_json<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<T>, StoreError> {
        self.backend
            .get(key)
            .await?
            .map(|bytes| parse_json(key, &bytes))
            .transpose()
    }

    async fn put_json_once<T: Serialize>(&self, key: &str, value: &T) -> Result<(), StoreError> {
        let bytes = encode(key, value)?;
        match self.backend.put_new(key, bytes.clone()).await? {
            PutOutcome::Created => Ok(()),
            PutOutcome::AlreadyExists => {
                if self.backend.get(key).await?.as_ref() == Some(&bytes) {
                    Ok(())
                } else {
                    Err(StoreError::Conflict(key.to_owned()))
                }
            }
        }
    }
}

fn encode<T: Serialize>(key: &str, value: &T) -> Result<Bytes, StoreError> {
    serde_json::to_vec_pretty(value)
        .map(Bytes::from)
        .map_err(|source| StoreError::Encode {
            key: key.to_owned(),
            source,
        })
}
