//! Append-only storydiff store: create-only objects, content-addressed blobs, sharded builds,
//! review events, and baselines derived from them.

mod fsck;
mod git;
mod http;
mod object_store;
mod repository;
mod s3;

use std::fmt;
use std::io;
use std::path::PathBuf;

use storydiff_core::{BuildId, EventId, SnapshotKey};
use thiserror::Error;
use url::Url;

pub use fsck::FsckReport;
pub use git::{GitHistory, LocalGit};
pub use http::{HttpConfig, HttpObjectStore};
pub use object_store::{FsObjectStore, ObjectStore, PutOutcome};
pub use repository::{BaselineSelector, BaselineView, CachedDiff, LoadedBuild, Store};
pub use s3::{S3Config, S3ObjectStore, S3Uri, error_chain};

/// Where a store lives: a local directory, `s3://bucket[/prefix]`, or `https://.../api/store`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreLocation {
    Fs(PathBuf),
    S3(S3Uri),
    Http(Url),
}

impl StoreLocation {
    /// `s3://` selects S3, `https://`/`http://` selects an HTTP store, any other `scheme://` is
    /// refused, and everything else is a local path.
    pub fn parse(s: &str) -> Result<Self, StoreError> {
        if s.starts_with("s3://") {
            S3Uri::parse(s).map(Self::S3)
        } else if s.starts_with("https://") || s.starts_with("http://") {
            let url = Url::parse(s)
                .map_err(|e| StoreError::Config(format!("invalid HTTP store URL: {e}")))?;
            http::validate_http_base(&url)?;
            Ok(Self::Http(url))
        } else if let Some((scheme, _)) = s.split_once("://") {
            Err(StoreError::Config(format!(
                "unsupported store URI scheme {scheme:?}; use a directory, s3://bucket[/prefix], or https://.../api/store"
            )))
        } else {
            Ok(Self::Fs(PathBuf::from(s)))
        }
    }
}

impl fmt::Display for StoreLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fs(path) => path.display().fmt(f),
            Self::S3(uri) => uri.fmt(f),
            Self::Http(url) => url.as_str().fmt(f),
        }
    }
}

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
    #[error("store configuration: {0}")]
    Config(String),
    #[error(
        "remote store request for {key:?} failed{}: {message}",
        .status.map(|s| format!(" with HTTP {s}")).unwrap_or_default()
    )]
    Remote {
        key: String,
        status: Option<u16>,
        message: String,
    },
    #[error("shard {index}-of-{count} does not fit build {build}")]
    InvalidShard {
        build: BuildId,
        index: u32,
        count: u32,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_location_tells_s3_uris_from_paths() {
        assert_eq!(
            StoreLocation::parse(".storydiff").unwrap(),
            StoreLocation::Fs(".storydiff".into())
        );
        assert_eq!(
            StoreLocation::parse("/tmp/s3:/x").unwrap(),
            StoreLocation::Fs("/tmp/s3:/x".into())
        );
        let s3 = StoreLocation::parse("s3://bucket/team/ci").unwrap();
        assert_eq!(
            s3,
            StoreLocation::S3(S3Uri {
                bucket: "bucket".into(),
                prefix: "team/ci/".into()
            })
        );
        assert_eq!(s3.to_string(), "s3://bucket/team/ci");
        let http = StoreLocation::parse("https://cloud.example.com/api/store").unwrap();
        assert_eq!(http.to_string(), "https://cloud.example.com/api/store");
        for bad in [
            "s3://",
            "s3://b/../x",
            "gs://bucket",
            "https://user:pass@host/x",
            "https://host/x?q=1",
        ] {
            assert!(
                matches!(StoreLocation::parse(bad), Err(StoreError::Config(_))),
                "accepted {bad:?}"
            );
        }
    }
}
