use chrono::{DateTime, Utc};
use serde::Serialize;
use storydiff_core::{
    BlobId, Browser, BuildHeader, BuildId, BuildStatus, BuildSummary, Counts, EffectiveDecision,
    EnvFingerprint, GitInfo, ReviewEvent, SnapshotResult, StorybookInfo, Verdict, compute_summary,
    effective_decision,
};
use storydiff_store::LoadedBuild;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RowDecision {
    None,
    Pending,
    Accepted,
    Rejected,
}

impl From<EffectiveDecision> for RowDecision {
    fn from(decision: EffectiveDecision) -> Self {
        match decision {
            EffectiveDecision::NotRequired => Self::None,
            EffectiveDecision::Pending => Self::Pending,
            EffectiveDecision::Accepted => Self::Accepted,
            EffectiveDecision::Rejected => Self::Rejected,
        }
    }
}

/// The stored images a row shows, as blob ids or as the URLs the UI loads them from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RowImages<T> {
    pub baseline: Option<T>,
    pub head: Option<T>,
    pub overlay: Option<T>,
    pub mask: Option<T>,
}

pub type RowImageUrls = RowImages<String>;

impl RowImages<BlobId> {
    pub(crate) fn of(row: &SnapshotResult) -> Self {
        let (overlay, mask) = match &row.verdict {
            Verdict::Changed(stats) => (stats.overlay, stats.mask),
            _ => (None, None),
        };
        Self {
            baseline: row.baseline.map(|i| i.blob),
            head: row.head.map(|i| i.blob),
            overlay,
            mask,
        }
    }

    pub(crate) fn ids(self) -> impl Iterator<Item = BlobId> {
        [self.baseline, self.head, self.overlay, self.mask]
            .into_iter()
            .flatten()
    }

    fn urls(&self, blob_url: impl Fn(&BlobId) -> String) -> RowImageUrls {
        let url = |id: Option<BlobId>| id.map(|id| blob_url(&id));
        RowImages {
            baseline: url(self.baseline),
            head: url(self.head),
            overlay: url(self.overlay),
            mask: url(self.mask),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ReviewRow {
    #[serde(flatten)]
    pub row: SnapshotResult,
    pub story_id: String,
    pub mode: String,
    pub browser: Browser,
    pub decision: RowDecision,
    pub needs_review: bool,
    pub urls: RowImageUrls,
}

#[derive(Debug, Clone, Serialize)]
pub struct BuildDetail {
    pub header: BuildHeader,
    pub summary: Option<BuildSummary>,
    pub status: BuildStatus,
    pub counts: Counts,
    pub complete: bool,
    pub reviews: Vec<ReviewEvent>,
    pub rows: Vec<ReviewRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BuildListItem {
    pub id: BuildId,
    pub created_at: DateTime<Utc>,
    pub git: GitInfo,
    pub storybook: StorybookInfo,
    pub env: EnvFingerprint,
    pub baseline: Option<BuildId>,
    pub status: BuildStatus,
    pub counts: Counts,
    pub env_mismatch: bool,
    pub duration_ms: Option<u64>,
    pub review_count: usize,
    pub complete: bool,
}

fn counts(build: &LoadedBuild) -> Counts {
    build.summary.as_ref().map_or_else(
        || compute_summary(&build.header, &build.shards, false, 0).counts,
        |summary| summary.counts,
    )
}

impl BuildDetail {
    /// `blob_url` maps a stored image to the URL the UI loads it from.
    pub fn new(build: LoadedBuild, blob_url: impl Fn(&BlobId) -> String) -> Self {
        let counts = counts(&build);
        let LoadedBuild {
            header,
            rows,
            summary,
            reviews,
            status,
            ..
        } = build;
        let rows = rows
            .into_iter()
            .map(|row| {
                let decision = effective_decision(&row, &reviews, header.accept_policy).into();
                ReviewRow {
                    story_id: row.key.story_id.to_string(),
                    mode: row.key.mode.to_string(),
                    browser: row.key.browser,
                    decision,
                    needs_review: row.verdict.needs_review(),
                    urls: RowImages::of(&row).urls(&blob_url),
                    row,
                }
            })
            .collect();
        Self {
            complete: summary.is_some(),
            header,
            summary,
            status,
            counts,
            reviews,
            rows,
        }
    }
}

impl From<&LoadedBuild> for BuildListItem {
    fn from(build: &LoadedBuild) -> Self {
        let header = &build.header;
        Self {
            id: header.id,
            created_at: header.created_at,
            git: header.git.clone(),
            storybook: header.storybook.clone(),
            env: header.env.clone(),
            baseline: header.baseline,
            status: build.status,
            counts: counts(build),
            env_mismatch: build.summary.as_ref().is_some_and(|s| s.env_mismatch),
            duration_ms: build.summary.as_ref().map(|s| s.duration_ms),
            review_count: build.reviews.len(),
            complete: build.summary.is_some(),
        }
    }
}
