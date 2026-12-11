use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::DiffOptions;
use crate::id::{Browser, BuildId};
use crate::result::SnapshotResult;
use crate::storybook::FilterConfig;

/// `store.json` at the store root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreMeta {
    pub schema: u32,
    pub format: u32,
}

/// Rendering environment; baselines from a different environment are flagged.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EnvFingerprint {
    pub os: String,
    pub arch: String,
    pub browser: Browser,
    pub browser_version: String,
    pub storydiff_version: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitInfo {
    pub commit: Option<String>,
    pub branch: Option<String>,
    pub pr: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorybookInfo {
    pub source: String,
    pub index_version: u32,
    pub story_count: u32,
}

/// Which review-requiring verdicts count as accepted without a review event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcceptPolicy {
    pub auto_accept_changed: bool,
    pub auto_accept_new: bool,
    pub auto_accept_removed: bool,
}

impl AcceptPolicy {
    pub const fn auto_all() -> Self {
        Self {
            auto_accept_changed: true,
            auto_accept_new: true,
            auto_accept_removed: true,
        }
    }
}

/// `builds/<id>/header.json`, written once when a build starts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildHeader {
    pub schema: u32,
    pub id: BuildId,
    pub created_at: DateTime<Utc>,
    pub git: GitInfo,
    pub storybook: StorybookInfo,
    pub env: EnvFingerprint,
    pub baseline: Option<BuildId>,
    pub shard_count: u32,
    pub diff: DiffOptions,
    pub accept_policy: AcceptPolicy,
    /// Which stories the build covers; every shard of the build captures with this filter.
    #[serde(default)]
    pub filter: FilterConfig,
}

/// `builds/<id>/shards/<index>-of-<count>.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShardResult {
    pub schema: u32,
    pub build: BuildId,
    pub index: u32,
    pub count: u32,
    pub rows: Vec<SnapshotResult>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub total: u32,
    pub unchanged: u32,
    pub changed: u32,
    pub new: u32,
    pub removed: u32,
    pub errored: u32,
    pub skipped: u32,
    pub hot_mismatch: u32,
    pub unstable: u32,
}

/// `builds/<id>/summary.json`, a pure function of the header and shards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildSummary {
    pub schema: u32,
    pub build: BuildId,
    pub shard_count: u32,
    pub missing_shards: Vec<u32>,
    pub counts: Counts,
    pub env_mismatch: bool,
    pub duration_ms: u64,
}

impl BuildSummary {
    pub fn is_complete(&self) -> bool {
        self.missing_shards.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ulid::Ulid;

    #[test]
    fn header_round_trips() {
        let header = BuildHeader {
            schema: crate::SCHEMA_VERSION,
            id: BuildId(Ulid::from_parts(1, 1)),
            created_at: DateTime::from_timestamp(1_765_000_000, 0).unwrap(),
            git: GitInfo {
                commit: Some("abc123".into()),
                branch: Some("main".into()),
                pr: Some(42),
            },
            storybook: StorybookInfo {
                source: "./storybook-static".into(),
                index_version: 5,
                story_count: 3,
            },
            env: EnvFingerprint {
                os: "macos".into(),
                arch: "aarch64".into(),
                browser: Browser::Chromium,
                browser_version: "159.0".into(),
                storydiff_version: "0.1.0".into(),
            },
            baseline: None,
            shard_count: 2,
            diff: DiffOptions::default(),
            accept_policy: AcceptPolicy::default(),
            filter: FilterConfig {
                skip: vec!["broken--*".into()],
                ..Default::default()
            },
        };
        let json = serde_json::to_value(&header).unwrap();
        assert_eq!(json["schema"], 1);
        assert_eq!(serde_json::from_value::<BuildHeader>(json).unwrap(), header);
        let meta = StoreMeta {
            schema: 1,
            format: 1,
        };
        assert_eq!(
            serde_json::to_value(&meta).unwrap(),
            serde_json::json!({"schema": 1, "format": 1})
        );
    }
}
