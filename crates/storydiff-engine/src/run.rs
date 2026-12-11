use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

use futures_util::future::join_all;
use storydiff_capture::{Browser, BrowserOptions, CaptureInfraError, apply_filter, discover};
use storydiff_core::{
    BuildHeader, EnvFingerprint, FilterConfig, GitInfo, RunDefaults, SCHEMA_VERSION, ShardResult,
    SkipReason, SnapshotResult, StoryEntry, StoryId, StoryIndex, Verdict, build_status, exit_code,
    rows_status, story_list_hash,
};
use storydiff_store::{BaselineSelector, BaselineView, GitHistory, Store};

use crate::snapshot::{Ctx, row};
use crate::{
    EngineError, RunConfig, RunOutcome, ShardSpec, env_fingerprint, show_build, start_build,
};

pub(crate) struct OverriddenGit<'a> {
    inner: Option<&'a dyn GitHistory>,
    pub info: GitInfo,
}

impl<'a> OverriddenGit<'a> {
    pub fn new(inner: Option<&'a dyn GitHistory>, overrides: &GitInfo) -> Self {
        let found = inner.map(|g| g.current_info()).unwrap_or_default();
        Self {
            inner,
            info: GitInfo {
                commit: overrides.commit.clone().or(found.commit),
                branch: overrides.branch.clone().or(found.branch),
                pr: overrides.pr.or(found.pr),
                repo: overrides.repo.clone().or(found.repo),
                pr_head_sha: overrides.pr_head_sha.clone().or(found.pr_head_sha),
            },
        }
    }
}

impl GitHistory for OverriddenGit<'_> {
    fn current_info(&self) -> GitInfo {
        self.info.clone()
    }

    fn first_parent_ancestors(&self, limit: usize) -> Vec<String> {
        let ancestors = self
            .inner
            .map(|g| g.first_parent_ancestors(limit))
            .unwrap_or_default();
        if ancestors.is_empty() {
            self.info.commit.iter().cloned().collect()
        } else {
            ancestors
        }
    }
}

/// The `index`-th of `count` contiguous, near-equal slices; empty when `index >= count`.
/// Contiguity keeps most stories of one CSF file on one shard and one tab.
pub fn shard_slice<T>(items: &[T], index: u32, count: u32) -> &[T] {
    let count = count.max(1) as usize;
    let index = (index as usize).min(count);
    let at = |i: usize| items.len() * i / count;
    &items[at(index)..at((index + 1).min(count))]
}

/// Captures, compares, and persists one build, or one shard of a build created with
/// [`crate::create_sharded_build`].
pub async fn run(
    config: &RunConfig,
    store: &Store,
    git: Option<&dyn GitHistory>,
) -> Result<RunOutcome, EngineError> {
    let started = Instant::now();
    config.defaults.diff.validate()?;
    let storybook = discover(&config.source, &FilterConfig::default()).await?;
    let browser = Browser::launch(BrowserOptions {
        binary: config.chrome_path.clone(),
        extra_args: Vec::new(),
        is_chromatic_ua: config.is_chromatic_ua,
    })
    .await?;
    let env = env_fingerprint(&browser.binary().version);

    let (header, baseline, selected, index) = match config.shard {
        None => {
            let selected = apply_filter(storybook.index.clone(), &config.filter)?;
            let label = storybook.source_label.as_str();
            let (header, baseline) = start_build(
                config,
                store,
                git,
                (label, &selected, &storybook.all_entries),
                env.clone(),
                1,
            )
            .await?;
            (header, baseline, selected, 0)
        }
        Some(shard) => {
            let (header, baseline, selected) = join_shard(
                config,
                store,
                shard,
                &env,
                &storybook.index,
                &storybook.all_entries,
            )
            .await?;
            (header, baseline, selected, shard.index)
        }
    };
    let env_mismatch = baseline.as_ref().is_some_and(|b| b.env != env);
    if env_mismatch {
        tracing::warn!("baseline was captured in a different environment; expect spurious diffs");
    }
    let defaults = RunDefaults {
        diff: header.diff,
        ..config.defaults.clone()
    };

    let stories = shard_slice(&selected.entries, index, header.shard_count);
    let workers = usize::from(defaults.concurrency)
        .max(1)
        .min(stories.len().max(1));
    let chunks = csf_chunks(stories, workers);
    tracing::info!(
        build = %header.id,
        stories = stories.len(),
        workers,
        baseline = ?baseline.as_ref().map(|b| b.build.to_string()),
        "capturing"
    );
    let ctx = Ctx {
        browser: &browser,
        base_url: &storybook.base_url,
        store,
        baseline: baseline.as_ref(),
        defaults: &defaults,
        stability_attempts: config.stability_attempts,
    };
    let next = AtomicUsize::new(0);
    let mut rows = Vec::new();
    for result in join_all((0..workers).map(|_| ctx.run_worker(&chunks, &next))).await {
        rows.extend(result?);
    }
    let invalidated = browser.is_index_invalidated();
    drop(browser);
    if invalidated {
        return Err(CaptureInfraError::IndexInvalidated.into());
    }

    rows.extend(untouched_baseline_rows(
        baseline.as_ref(),
        &rows,
        stories,
        &selected.entries,
        &storybook.all_entries,
        index == 0,
    ));
    rows.sort_by(|a, b| a.key.cmp(&b.key));

    let shard = ShardResult {
        schema: SCHEMA_VERSION,
        build: header.id,
        index,
        count: header.shard_count,
        rows,
    };
    store.write_shard(&shard).await?;
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (summary, status) = if config.shard.is_none() {
        let summary = store
            .finalize(&header.id, env_mismatch, duration_ms)
            .await?;
        let status = build_status(&summary, &shard.rows, &[], header.accept_policy);
        (Some(summary), status)
    } else {
        (None, rows_status(&shard.rows, &[], header.accept_policy))
    };
    Ok(RunOutcome {
        exit_code: exit_code(status, config.exit_zero_on_changes),
        header,
        summary,
        status,
        rows: shard.rows,
        env_mismatch,
        duration_ms,
    })
}

/// Loads the build a shard belongs to, the baseline its header pinned, and the stories it covers,
/// which must be the list the build was created over.
async fn join_shard(
    config: &RunConfig,
    store: &Store,
    shard: ShardSpec,
    env: &EnvFingerprint,
    index: &StoryIndex,
    all_entries: &[StoryEntry],
) -> Result<(BuildHeader, Option<BaselineView>, StoryIndex), EngineError> {
    let build = show_build(store, &shard.build_id).await?;
    let header = build.header;
    if shard.count != header.shard_count || shard.index >= shard.count {
        return Err(EngineError::Usage(format!(
            "shard {}/{} does not fit build {} with {} shards (shards are 0-based)",
            shard.index, shard.count, header.id, header.shard_count
        )));
    }
    if build.shards.iter().any(|s| s.index == shard.index) {
        return Err(EngineError::Usage(format!(
            "shard {}/{} of build {} is already written",
            shard.index, shard.count, header.id
        )));
    }
    if config.filter != FilterConfig::default() && config.filter != header.filter {
        return Err(EngineError::Usage(format!(
            "build {} was created with filter {:?}; shard runs use it and take no filter of their own",
            header.id, header.filter
        )));
    }
    if &header.env != env {
        tracing::warn!(build_env = ?header.env, shard_env = ?env, "shard runs in a different environment than the build header");
    }
    let selected = apply_filter(index.clone(), &header.filter)?;
    let expected = header.storybook.story_list_hash.ok_or_else(|| {
        EngineError::Usage(format!(
            "build {} has no story_list_hash; recreate the build before running shards",
            header.id
        ))
    })?;
    if story_list_hash(&selected.entries) != expected {
        return Err(EngineError::Usage(format!(
            "this Storybook's stories differ from the ones build {} was created over; every \
             shard must run against the same Storybook build",
            header.id
        )));
    }
    if let Some(expected_known) = header.storybook.known_story_list_hash {
        if story_list_hash(all_entries) != expected_known {
            return Err(EngineError::Usage(format!(
                "this Storybook's unfiltered story index differs from build {}; every shard \
                 must run against the same Storybook build",
                header.id
            )));
        }
    }
    let baseline = match (header.baseline, &header.baseline_reviews) {
        (Some(id), Some(reviews)) => Some(store.resolve_baseline_pinned(&id, reviews).await?),
        (Some(id), None) => {
            store
                .resolve_baseline(&BaselineSelector::Build(id), None)
                .await?
        }
        (None, _) => None,
    };
    Ok((header, baseline, selected))
}

/// Work items for the tabs: runs of stories from one CSF file, small enough that tabs pulling
/// them from a shared queue finish close together.
fn csf_chunks(stories: &[StoryEntry], workers: usize) -> Vec<&[StoryEntry]> {
    let max = stories.len().div_ceil(workers.max(1) * 4).max(1);
    stories
        .chunk_by(|a, b| a.import_path == b.import_path)
        .flat_map(|group| group.chunks(max))
        .collect()
}

/// A filtered-out story stays `Skipped` with its baseline, so a partial run never drops it from
/// the next baseline. Shard 0 alone reports stories that no shard ran.
fn untouched_baseline_rows(
    baseline: Option<&BaselineView>,
    captured: &[SnapshotResult],
    ran: &[StoryEntry],
    selected: &[StoryEntry],
    known: &[StoryEntry],
    first_shard: bool,
) -> Vec<SnapshotResult> {
    let Some(baseline) = baseline else {
        return Vec::new();
    };
    let covered: BTreeSet<_> = captured.iter().map(|r| &r.key).collect();
    let ids = |stories: &[StoryEntry]| -> BTreeSet<StoryId> {
        stories.iter().map(|s| s.id.clone()).collect()
    };
    let (ran, selected) = (ids(ran), ids(selected));
    let known: BTreeMap<&StoryId, &StoryEntry> = known.iter().map(|s| (&s.id, s)).collect();
    baseline
        .images
        .keys()
        .filter(|key| !covered.contains(key))
        .filter_map(|key| {
            let story = &key.story_id;
            let verdict = if ran.contains(story) {
                Verdict::Removed
            } else if selected.contains(story) || !first_shard {
                return None;
            } else if known.contains_key(story) {
                Verdict::Skipped {
                    reason: SkipReason::Filtered,
                }
            } else {
                Verdict::Removed
            };
            Some(row(
                key.clone(),
                known.get(story).copied(),
                verdict,
                Some(baseline),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn story(id: &str, import_path: &str) -> StoryEntry {
        StoryEntry {
            id: id.parse().unwrap(),
            title: String::new(),
            name: String::new(),
            import_path: import_path.into(),
            tags: Vec::new(),
        }
    }

    #[test]
    fn chunks_never_cross_a_csf_file() {
        let stories: Vec<StoryEntry> = (0..10)
            .map(|i| story(&format!("s--{i}"), if i < 7 { "a.js" } else { "b.js" }))
            .collect();
        let chunks = csf_chunks(&stories, 1);
        let sizes: Vec<usize> = chunks.iter().map(|c| c.len()).collect();
        assert_eq!(sizes, [3, 3, 1, 3]);
        assert!(
            chunks
                .iter()
                .all(|c| c.iter().all(|s| s.import_path == c[0].import_path))
        );
        assert!(csf_chunks(&[], 4).is_empty());
    }

    #[test]
    fn untouched_baselines_keep_their_rects_or_are_removed() {
        use storydiff_core::{Browser, Digest, ImageRef, PixelHash, Rect, SnapshotKey};
        let image = ImageRef {
            blob: storydiff_core::BlobId(Digest::from_bytes([1; 32])),
            pixels: PixelHash(Digest::from_bytes([2; 32])),
            width: 10,
            height: 10,
            bytes: 100,
        };
        let filtered: SnapshotKey = "kept--story@default@chromium".parse().unwrap();
        let deleted: SnapshotKey = "gone--story@default@chromium".parse().unwrap();
        let rects = vec![Rect {
            x: 1,
            y: 2,
            width: 3,
            height: 4,
        }];
        let baseline = BaselineView {
            build: "01ARZ3NDEKTSV4RRFFQ69G5FAV".parse().unwrap(),
            env: EnvFingerprint {
                os: "macos".into(),
                arch: "aarch64".into(),
                browser: Browser::Chromium,
                browser_version: "1".into(),
                storydiff_version: "0".into(),
            },
            images: [(filtered.clone(), image), (deleted.clone(), image)].into(),
            ignore_rects: [(filtered.clone(), rects.clone())].into(),
            review_ids: Vec::new(),
        };
        let known = [story("kept--story", "kept.js")];

        let rows = untouched_baseline_rows(Some(&baseline), &[], &[], &[], &known, true);
        let [gone, kept] = rows.as_slice() else {
            panic!("{rows:?}");
        };
        assert_eq!(gone.key, deleted);
        assert_eq!(gone.verdict, Verdict::Removed);
        assert!(gone.baseline_ignore_rects.is_empty());
        assert_eq!(
            kept.verdict,
            Verdict::Skipped {
                reason: SkipReason::Filtered
            }
        );
        assert_eq!(kept.baseline, Some(image));
        assert_eq!(kept.baseline_ignore_rects, rects);
        assert!(untouched_baseline_rows(Some(&baseline), &[], &[], &[], &known, false).is_empty());
    }

    #[test]
    fn shard_slices_are_contiguous_and_cover_everything() {
        let items: Vec<u32> = (0..10).collect();
        for count in 1..=12 {
            let joined: Vec<u32> = (0..count)
                .flat_map(|i| shard_slice(&items, i, count).iter().copied())
                .collect();
            assert_eq!(joined, items, "count {count}");
        }
        assert_eq!(shard_slice(&items, 0, 3), [0, 1, 2]);
        assert_eq!(shard_slice(&items, 2, 3), [6, 7, 8, 9]);
        assert!(shard_slice(&items, 5, 3).is_empty());
        assert!(shard_slice::<u32>(&[], 0, 4).is_empty());
    }
}
