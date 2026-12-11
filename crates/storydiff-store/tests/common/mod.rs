use std::collections::BTreeMap;

use bytes::Bytes;
use chrono::DateTime;
use storydiff_core::{
    AcceptPolicy, BlobId, Browser, BuildHeader, BuildId, Decision, DiffOptions, DiffStats, Digest,
    EnvFingerprint, EventId, GitInfo, ImageRef, PixelHash, ReviewEvent, ReviewScope, ReviewTarget,
    Reviewer, ReviewerKind, SCHEMA_VERSION, ShardResult, SnapshotKey, SnapshotResult,
    StorybookInfo, Verdict,
};
use storydiff_store::{GitHistory, Store};
use ulid::Ulid;

pub fn build_id(seq: u64) -> BuildId {
    BuildId(Ulid::from_parts(1_765_000_000_000 + seq, 0))
}

pub fn header(id: BuildId, commit: &str, shard_count: u32) -> BuildHeader {
    BuildHeader {
        schema: SCHEMA_VERSION,
        id,
        created_at: DateTime::from_timestamp(1_765_000_000, 0).unwrap(),
        git: GitInfo {
            commit: Some(commit.into()),
            branch: Some("feature/x".into()),
            pr: Some(7),
            repo: None,
            pr_head_sha: None,
        },
        storybook: StorybookInfo {
            source: "./storybook-static".into(),
            index_version: 5,
            story_count: 3,
            story_list_hash: None,
            known_story_list_hash: None,
        },
        env: EnvFingerprint {
            os: "macos".into(),
            arch: "aarch64".into(),
            browser: Browser::Chromium,
            browser_version: "159.0".into(),
            storydiff_version: "0.1.0".into(),
        },
        baseline: None,
        baseline_reviews: None,
        shard_count,
        diff: DiffOptions::default(),
        accept_policy: AcceptPolicy {
            auto_accept_new: true,
            ..AcceptPolicy::default()
        },
        filter: Default::default(),
    }
}

pub async fn image(store: &Store, tag: &str) -> ImageRef {
    let png = Bytes::from(format!("png:{tag}"));
    let bytes = png.len() as u64;
    let blob = store.put_blob(png).await.unwrap();
    ImageRef {
        blob,
        pixels: PixelHash(Digest::from_bytes(*blake3::hash(tag.as_bytes()).as_bytes())),
        width: 10,
        height: 10,
        bytes,
    }
}

pub fn key(story: &str) -> SnapshotKey {
    format!("{story}@default@chromium").parse().unwrap()
}

pub fn stats(overlay: Option<BlobId>) -> DiffStats {
    DiffStats {
        diff_pixels: 5,
        aa_pixels: 0,
        sub_threshold_pixels: 0,
        ignored_pixels: 0,
        overflow_pixels: 0,
        total_pixels: 100,
        diff_ratio: 0.05,
        max_delta: 1.0,
        bbox: None,
        regions: Vec::new(),
        size_changed: false,
        dimension_change: None,
        overlay,
        mask: None,
    }
}

pub fn row(
    story: &str,
    verdict: Verdict,
    baseline: Option<ImageRef>,
    head: Option<ImageRef>,
) -> SnapshotResult {
    SnapshotResult {
        key: key(story),
        title: "Example".into(),
        name: story.into(),
        import_path: "./x.stories.ts".into(),
        verdict,
        baseline,
        head,
        ignore_rects: Vec::new(),
        baseline_ignore_rects: Vec::new(),
        hot_mismatch: false,
        unstable: false,
        truncated: false,
        capture_ms: 1,
    }
}

pub fn shard(build: BuildId, index: u32, count: u32, rows: Vec<SnapshotResult>) -> ShardResult {
    ShardResult {
        schema: SCHEMA_VERSION,
        build,
        index,
        count,
        rows,
    }
}

pub fn review(seq: u64, build: BuildId, decision: Decision, row: &SnapshotResult) -> ReviewEvent {
    ReviewEvent {
        schema: SCHEMA_VERSION,
        id: EventId(Ulid::from_parts(1_765_100_000_000 + seq, 0)),
        build,
        decision,
        scope: ReviewScope::Targets(vec![ReviewTarget {
            key: row.key.clone(),
            head: row.head.map(|h| h.pixels),
        }]),
        reviewer: Reviewer {
            kind: ReviewerKind::Human,
            name: "jane".into(),
        },
        at: DateTime::from_timestamp(1_765_000_100, 0).unwrap(),
        comment: None,
    }
}

pub struct FakeGit {
    branch: Option<String>,
    ancestors: Vec<String>,
}

impl GitHistory for FakeGit {
    fn current_info(&self) -> GitInfo {
        GitInfo {
            commit: self.ancestors.first().cloned(),
            branch: self.branch.clone(),
            pr: None,
            repo: None,
            pr_head_sha: None,
        }
    }

    fn first_parent_ancestors(&self, limit: usize) -> Vec<String> {
        self.ancestors.iter().take(limit).cloned().collect()
    }
}

pub fn fake_git(branch: Option<&str>, ancestors: &[&str]) -> FakeGit {
    FakeGit {
        branch: branch.map(str::to_owned),
        ancestors: ancestors.iter().map(|s| (*s).to_owned()).collect(),
    }
}

pub fn images(pairs: &[(&str, ImageRef)]) -> BTreeMap<SnapshotKey, ImageRef> {
    pairs
        .iter()
        .map(|(story, img)| (key(story), *img))
        .collect()
}

pub async fn first_build(store: &Store, id: BuildId, commit: &str) -> [ImageRef; 3] {
    let imgs = [
        image(store, "a1").await,
        image(store, "b1").await,
        image(store, "c1").await,
    ];
    store.create_build(&header(id, commit, 2)).await.unwrap();
    let s0 = shard(id, 0, 2, vec![row("a", Verdict::New, None, Some(imgs[0]))]);
    let s1 = shard(
        id,
        1,
        2,
        vec![
            row("b", Verdict::New, None, Some(imgs[1])),
            row("c", Verdict::New, None, Some(imgs[2])),
        ],
    );
    let (r0, r1) = tokio::join!(store.write_shard(&s0), store.write_shard(&s1));
    r0.unwrap();
    r1.unwrap();
    assert!(store.finalize(&id, false, 10).await.unwrap().is_complete());
    imgs
}
