//! Discovery, capture, comparison, persistence, and the build lifecycle around them, shared by
//! every frontend (the CLI today).

mod run;
mod snapshot;

use std::path::PathBuf;

use chrono::Utc;
use storydiff_capture::{CaptureInfraError, StorybookSource, discover, find_browser};
use storydiff_core::{
    AcceptPolicy, BlobId, BuildHeader, BuildId, BuildStatus, BuildSummary, ConfigError, Decision,
    EnvFingerprint, EventId, ExitCode, FilterConfig, GitInfo, ReviewEvent, ReviewScope,
    ReviewTarget, Reviewer, RunDefaults, SCHEMA_VERSION, SnapshotKey, SnapshotResult, StoryIndex,
    StorybookInfo, build_status, exit_code, story_list_hash,
};
use storydiff_image::ImageError;
use storydiff_store::{BaselineSelector, BaselineView, GitHistory, LoadedBuild, Store, StoreError};
use thiserror::Error;
use ulid::Ulid;

pub use run::{run, shard_slice};

pub const DEFAULT_STABILITY_ATTEMPTS: u8 = 3;

/// One shard of a build created with [`create_sharded_build`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShardSpec {
    pub build_id: BuildId,
    /// 0-based.
    pub index: u32,
    pub count: u32,
}

#[derive(Debug, Clone)]
pub struct RunConfig {
    pub source: StorybookSource,
    pub filter: FilterConfig,
    pub baseline: BaselineSelector,
    pub defaults: RunDefaults,
    pub accept_policy: AcceptPolicy,
    /// Fields set here win over what the checkout reports.
    pub git_override: GitInfo,
    pub chrome_path: Option<PathBuf>,
    pub is_chromatic_ua: bool,
    pub exit_zero_on_changes: bool,
    pub shard: Option<ShardSpec>,
    /// At most this many cold captures confirm a mismatch with the baseline.
    pub stability_attempts: u8,
}

impl RunConfig {
    pub fn new(source: StorybookSource) -> Self {
        Self {
            source,
            filter: FilterConfig::default(),
            baseline: BaselineSelector::Auto,
            defaults: RunDefaults::default(),
            accept_policy: AcceptPolicy::default(),
            git_override: GitInfo::default(),
            chrome_path: None,
            is_chromatic_ua: false,
            exit_zero_on_changes: false,
            shard: None,
            stability_attempts: DEFAULT_STABILITY_ATTEMPTS,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunOutcome {
    pub header: BuildHeader,
    /// `None` for a shard run: the build is summarized by [`finalize_build`].
    pub summary: Option<BuildSummary>,
    /// For a shard run, the status of this shard's rows alone.
    pub status: BuildStatus,
    pub exit_code: ExitCode,
    /// This run's rows, sorted by key.
    pub rows: Vec<SnapshotResult>,
    pub env_mismatch: bool,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FinalizedBuild {
    pub summary: BuildSummary,
    pub status: BuildStatus,
    pub exit_code: ExitCode,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewOutcome {
    pub event: ReviewEvent,
    pub status: BuildStatus,
    pub exit_code: ExitCode,
    /// The reviewed build with `event` folded in.
    pub build: LoadedBuild,
}

#[derive(Debug, Error)]
pub enum EngineError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("{0}")]
    Usage(String),
    #[error(transparent)]
    Capture(#[from] CaptureInfraError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error("baseline blob {0} is missing from the store")]
    MissingBlob(BlobId),
}

impl EngineError {
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Config(_)
            | Self::Usage(_)
            | Self::Capture(
                CaptureInfraError::MissingStaticDir(_)
                | CaptureInfraError::Glob(_)
                | CaptureInfraError::Url(_)
                | CaptureInfraError::Index(_),
            )
            | Self::Store(StoreError::BuildNotFound(_) | StoreError::IncompleteBuild(_)) => {
                ExitCode::UsageOrConfig
            }
            Self::Capture(_) | Self::Store(_) | Self::Image(_) | Self::MissingBlob(_) => {
                ExitCode::Infrastructure
            }
        }
    }
}

pub async fn discover_stories(
    source: &StorybookSource,
    filter: &FilterConfig,
) -> Result<StoryIndex, EngineError> {
    Ok(discover(source, filter).await?.index)
}

/// Writes the header of a build whose `shard_count` shards run separately, possibly on other
/// machines, through [`run`] with [`RunConfig::shard`] set. The baseline is fixed here so every
/// shard compares against the same build.
pub async fn create_sharded_build(
    config: &RunConfig,
    shard_count: u32,
    store: &Store,
    git: Option<&dyn GitHistory>,
) -> Result<BuildHeader, EngineError> {
    if shard_count == 0 {
        return Err(EngineError::Usage("--shards must be at least 1".into()));
    }
    config.defaults.diff.validate()?;
    let storybook = discover(&config.source, &config.filter).await?;
    let chrome = config.chrome_path.clone();
    let binary = tokio::task::spawn_blocking(move || find_browser(chrome.as_deref()))
        .await
        .map_err(|e| CaptureInfraError::Launch(e.to_string()))??;
    let (header, _) = start_build(
        config,
        store,
        git,
        (
            &storybook.source_label,
            &storybook.index,
            &storybook.all_entries,
        ),
        env_fingerprint(&binary.version),
        shard_count,
    )
    .await?;
    Ok(header)
}

/// Summarizes a build once every shard is written. A build with missing shards stays
/// `Incomplete` and nothing is persisted.
pub async fn finalize_build(
    store: &Store,
    build_id: &BuildId,
    env_mismatch: bool,
    duration_ms: u64,
) -> Result<FinalizedBuild, EngineError> {
    let summary = store.finalize(build_id, env_mismatch, duration_ms).await?;
    let status = show_build(store, build_id).await?.status;
    Ok(FinalizedBuild {
        exit_code: exit_code(status, false),
        summary,
        status,
    })
}

pub async fn baseline_env_mismatch(
    store: &Store,
    header: &BuildHeader,
) -> Result<bool, EngineError> {
    let Some(baseline) = header.baseline else {
        return Ok(false);
    };
    Ok(show_build(store, &baseline).await?.header.env != header.env)
}

/// Appends a review of the given keys, or of every row when `keys` is `None`. Each target is
/// pinned to the head pixels its row captured, so the decision cannot apply to other pixels.
pub async fn append_review(
    store: &Store,
    build_id: &BuildId,
    decision: Decision,
    keys: Option<&[SnapshotKey]>,
    reviewer: Reviewer,
    comment: Option<String>,
) -> Result<ReviewOutcome, EngineError> {
    let mut build = show_build(store, build_id).await?;
    let scope = match keys {
        // Shards written later would fall under an `All` that nobody saw them for.
        None if build.summary.is_none() => {
            return Err(EngineError::Usage(
                "cannot review --all on an incomplete build; finalize it first or pass explicit \
                 --key targets"
                    .into(),
            ));
        }
        None => ReviewScope::All,
        Some([]) => return Err(EngineError::Usage("no snapshot keys to review".into())),
        Some(keys) => ReviewScope::Targets(
            keys.iter()
                .map(|key| {
                    let at = build
                        .rows
                        .binary_search_by(|row| row.key.cmp(key))
                        .map_err(|_| {
                            EngineError::Usage(format!("build {build_id} has no snapshot {key}"))
                        })?;
                    let row = &build.rows[at];
                    Ok(ReviewTarget {
                        key: key.clone(),
                        head: row.head.map(|h| h.pixels),
                    })
                })
                .collect::<Result<_, EngineError>>()?,
        ),
    };
    let event = ReviewEvent {
        schema: SCHEMA_VERSION,
        id: EventId(Ulid::new()),
        build: *build_id,
        decision,
        scope,
        reviewer,
        at: Utc::now(),
        comment,
    };
    store.append_review(&event).await?;
    build.reviews.push(event.clone());
    build.reviews.sort_by_key(|e| e.id);
    build.status = build
        .summary
        .as_ref()
        .map_or(BuildStatus::Incomplete, |summary| {
            build_status(
                summary,
                &build.rows,
                &build.reviews,
                build.header.accept_policy,
            )
        });
    Ok(ReviewOutcome {
        event,
        exit_code: exit_code(build.status, false),
        status: build.status,
        build,
    })
}

pub async fn latest_build(store: &Store) -> Result<BuildId, EngineError> {
    store
        .list_builds()
        .await?
        .last()
        .copied()
        .ok_or_else(|| EngineError::Usage("the store has no builds yet".into()))
}

pub async fn show_build(store: &Store, id: &BuildId) -> Result<LoadedBuild, EngineError> {
    store
        .load_build(id)
        .await?
        .ok_or(EngineError::Store(StoreError::BuildNotFound(*id)))
}

fn env_fingerprint(browser_version: &str) -> EnvFingerprint {
    EnvFingerprint {
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        browser: storydiff_core::Browser::Chromium,
        browser_version: browser_version.to_owned(),
        storydiff_version: env!("CARGO_PKG_VERSION").to_owned(),
    }
}

/// Resolves the baseline, then writes the header of a new build over `stories`, which `source`
/// labels.
async fn start_build(
    config: &RunConfig,
    store: &Store,
    git: Option<&dyn GitHistory>,
    (source, stories, all_entries): (&str, &StoryIndex, &[storydiff_core::StoryEntry]),
    env: EnvFingerprint,
    shard_count: u32,
) -> Result<(BuildHeader, Option<BaselineView>), EngineError> {
    let git = run::OverriddenGit::new(git, &config.git_override);
    let baseline = store.resolve_baseline(&config.baseline, Some(&git)).await?;
    let header = BuildHeader {
        schema: SCHEMA_VERSION,
        id: BuildId(Ulid::new()),
        created_at: Utc::now(),
        git: git.info,
        storybook: StorybookInfo {
            source: source.to_owned(),
            index_version: stories.version,
            story_count: u32::try_from(stories.entries.len()).unwrap_or(u32::MAX),
            story_list_hash: Some(story_list_hash(&stories.entries)),
            known_story_list_hash: Some(story_list_hash(all_entries)),
        },
        env,
        baseline: baseline.as_ref().map(|b| b.build),
        baseline_reviews: baseline.as_ref().map(|b| b.review_ids.clone()),
        shard_count,
        diff: config.defaults.diff,
        accept_policy: config.accept_policy,
        filter: config.filter.clone(),
    };
    store.create_build(&header).await?;
    Ok((header, baseline))
}
