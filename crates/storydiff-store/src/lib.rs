//! Append-only storydiff store: create-only objects, content-addressed blobs, sharded builds,
//! review events, and baselines derived from them.

mod fsck;
mod git;
mod object_store;
mod repository;

use std::io;

use storydiff_core::{BuildId, EventId, SnapshotKey};
use thiserror::Error;

pub use fsck::FsckReport;
pub use git::{GitHistory, LocalGit};
pub use object_store::{FsObjectStore, ObjectStore, PutOutcome};
pub use repository::{BaselineSelector, BaselineView, CachedDiff, LoadedBuild, Store};

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("invalid object key {0:?}")]
    InvalidKey(String),
    #[error("i/o error at {key:?}: {source}")]
    Io {
        key: String,
        #[source]
        source: io::Error,
    },
    #[error("corrupt object {key:?}: {source}")]
    Corrupt {
        key: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("cannot encode {key:?}: {source}")]
    Encode {
        key: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported store format {0}")]
    UnsupportedFormat(u32),
    #[error("object {0:?} already exists with different content")]
    Conflict(String),
    #[error("build {0} not found")]
    BuildNotFound(BuildId),
    #[error("build {0} is not complete")]
    IncompleteBuild(BuildId),
    #[error("pinned review {event} for build {build} is missing from the store")]
    MissingReview { build: BuildId, event: EventId },
    #[error(
        "build {build} captured these keys in more than one shard: {}",
        .keys.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
    )]
    DuplicateKeys {
        build: BuildId,
        keys: Vec<SnapshotKey>,
    },
    #[error("shard {index}-of-{count} does not fit build {build}")]
    InvalidShard {
        build: BuildId,
        index: u32,
        count: u32,
    },
}
