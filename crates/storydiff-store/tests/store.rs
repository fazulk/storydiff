use std::collections::BTreeMap;
use std::path::Path;

use bytes::Bytes;
use chrono::DateTime;
use storydiff_core::{
    AcceptPolicy, BlobId, Browser, BuildHeader, BuildId, BuildStatus, Decision, DiffOptions,
    DiffRecord, DiffStats, Digest, EnvFingerprint, EventId, GitInfo, ImageRef, MatchTier,
    PixelHash, Rect, ReviewEvent, ReviewScope, ReviewTarget, Reviewer, ReviewerKind,
    SCHEMA_VERSION, ShardResult, SkipReason, SnapshotKey, SnapshotResult, StorybookInfo, Verdict,
};
use storydiff_store::{BaselineSelector, GitHistory, Store, StoreError};
use ulid::Ulid;

fn build_id(seq: u64) -> BuildId {
    BuildId(Ulid::from_parts(1_765_000_000_000 + seq, 0))
}

fn header(id: BuildId, commit: &str, shard_count: u32) -> BuildHeader {
    BuildHeader {
        schema: SCHEMA_VERSION,
        id,
        created_at: DateTime::from_timestamp(1_765_000_000, 0).unwrap(),
        git: GitInfo {
            commit: Some(commit.into()),
            branch: Some("feature/x".into()),
            pr: Some(7),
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

async fn image(store: &Store, tag: &str) -> ImageRef {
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

fn key(story: &str) -> SnapshotKey {
    format!("{story}@default@chromium").parse().unwrap()
}

fn stats(overlay: Option<BlobId>) -> DiffStats {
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

fn row(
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

fn shard(build: BuildId, index: u32, count: u32, rows: Vec<SnapshotResult>) -> ShardResult {
    ShardResult {
        schema: SCHEMA_VERSION,
        build,
        index,
        count,
        rows,
    }
}

fn review(seq: u64, build: BuildId, decision: Decision, row: &SnapshotResult) -> ReviewEvent {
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

struct FakeGit {
    branch: Option<String>,
    ancestors: Vec<String>,
}

impl GitHistory for FakeGit {
    fn current_info(&self) -> GitInfo {
        GitInfo {
            commit: self.ancestors.first().cloned(),
            branch: self.branch.clone(),
            pr: None,
        }
    }

    fn first_parent_ancestors(&self, limit: usize) -> Vec<String> {
        self.ancestors.iter().take(limit).cloned().collect()
    }
}

fn fake_git(branch: Option<&str>, ancestors: &[&str]) -> FakeGit {
    FakeGit {
        branch: branch.map(str::to_owned),
        ancestors: ancestors.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn images(pairs: &[(&str, ImageRef)]) -> BTreeMap<SnapshotKey, ImageRef> {
    pairs
        .iter()
        .map(|(story, img)| (key(story), *img))
        .collect()
}

async fn first_build(store: &Store, id: BuildId, commit: &str) -> [ImageRef; 3] {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sharded_build_lifecycle_and_baseline_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_fs(dir.path()).await.unwrap();

    let b1 = build_id(1);
    let [a1, b1img, c1] = first_build(&store, b1, "c1").await;
    let loaded = store.load_build(&b1).await.unwrap().unwrap();
    assert_eq!(
        loaded.status,
        BuildStatus::Accepted,
        "auto_accept_new accepts New rows"
    );
    assert_eq!(loaded.summary.unwrap().counts.new, 3);
    assert_eq!(loaded.rows.len(), 3);

    let b2 = build_id(2);
    let [a2, b2img, c2] = [
        image(&store, "a2").await,
        image(&store, "b2").await,
        image(&store, "c2").await,
    ];
    store.create_build(&header(b2, "c2", 2)).await.unwrap();
    let rows = [
        row("a", Verdict::Changed(stats(None)), Some(a1), Some(a2)),
        row("b", Verdict::Changed(stats(None)), Some(b1img), Some(b2img)),
        row("c", Verdict::Changed(stats(None)), Some(c1), Some(c2)),
    ];
    let s0 = shard(b2, 0, 2, vec![rows[0].clone()]);
    let s1 = shard(b2, 1, 2, vec![rows[1].clone(), rows[2].clone()]);
    let (r0, r1) = tokio::join!(store.write_shard(&s0), store.write_shard(&s1));
    r0.unwrap();
    r1.unwrap();

    store
        .write_shard(&s0)
        .await
        .expect("identical rewrite is a no-op");
    let mut altered = s0.clone();
    altered.rows.clear();
    assert!(matches!(
        store.write_shard(&altered).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        store.write_shard(&shard(b2, 2, 2, Vec::new())).await,
        Err(StoreError::InvalidShard { .. })
    ));

    let summary = store.finalize(&b2, false, 20).await.unwrap();
    assert_eq!(summary.counts.changed, 3);
    let again = store.finalize(&b2, true, 99).await.unwrap();
    assert_eq!(again, summary, "the first finalized summary is kept");
    assert_eq!(
        store.load_build(&b2).await.unwrap().unwrap().status,
        BuildStatus::Pending
    );

    store
        .append_review(&review(2, b2, Decision::Reject, &rows[1]))
        .await
        .unwrap();
    store
        .append_review(&review(1, b2, Decision::Accept, &rows[0]))
        .await
        .unwrap();
    let reviews = store.reviews(&b2).await.unwrap();
    assert_eq!(
        reviews.iter().map(|e| e.decision).collect::<Vec<_>>(),
        [Decision::Accept, Decision::Reject]
    );
    let loaded = store.load_build(&b2).await.unwrap().unwrap();
    assert_eq!(loaded.status, BuildStatus::Rejected);
    assert_eq!(loaded.reviews, reviews);

    let view = store
        .resolve_baseline(&BaselineSelector::Build(b2), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(view.build, b2);
    assert_eq!(
        view.images,
        images(&[("a", a2), ("b", b1img), ("c", c1)]),
        "accepted Changed advances; rejected and pending keep the old baseline"
    );

    let auto = |ancestors: &'static [&'static str], branch: Option<&'static str>| {
        let store = store.clone();
        async move {
            let git = fake_git(branch, ancestors);
            store
                .resolve_baseline(&BaselineSelector::Auto, Some(&git))
                .await
                .unwrap()
                .map(|v| v.build)
        }
    };
    assert_eq!(auto(&["c2", "c1"], None).await, Some(b2));
    assert_eq!(
        auto(&["c3", "c1"], None).await,
        Some(b1),
        "nearest ancestor wins"
    );
    assert_eq!(
        auto(&["zz"], Some("feature/x")).await,
        Some(b2),
        "branch fallback"
    );
    assert_eq!(auto(&["zz"], Some("main")).await, None);
    assert_eq!(
        store
            .resolve_baseline(&BaselineSelector::Auto, None)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        store
            .resolve_baseline(&BaselineSelector::None, None)
            .await
            .unwrap(),
        None
    );
    let by_branch = store
        .resolve_baseline(&BaselineSelector::Branch("feature/x".into()), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_branch.build, b2);

    assert_eq!(store.list_builds().await.unwrap(), [b1, b2]);
    for marker in ["index/commits/c1", "index/prs/7"] {
        assert!(
            store
                .backend()
                .exists(&format!("{marker}/{b1}"))
                .await
                .unwrap()
        );
    }
    let report = store.fsck().await.unwrap();
    assert!(report.is_ok(), "{:?}", report.errors);
    assert_eq!((report.builds_checked, report.reviews_checked), (2, 2));
}

#[tokio::test]
async fn diff_cache_round_trips_and_satisfies_fsck_references() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_fs(dir.path()).await.unwrap();
    let (base, head) = (image(&store, "base").await, image(&store, "head").await);
    let cfg = DiffOptions::default().config_hash();
    assert!(
        store
            .get_diff_cache(base.pixels, head.pixels, cfg)
            .await
            .unwrap()
            .is_none()
    );

    let overlay_id = BlobId(Digest::from_bytes(*blake3::hash(b"overlay").as_bytes()));
    let record = DiffRecord {
        schema: SCHEMA_VERSION,
        base: base.pixels,
        head: head.pixels,
        config_hash: cfg,
        options: DiffOptions::default(),
        stats: stats(Some(overlay_id)),
    };
    store
        .put_diff_cache(
            &record,
            Bytes::from_static(b"mask"),
            Bytes::from_static(b"overlay"),
        )
        .await
        .unwrap();
    let cached = store
        .get_diff_cache(base.pixels, head.pixels, cfg)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cached.record, record);
    assert_eq!(
        store
            .backend()
            .get(&cached.overlay_key)
            .await
            .unwrap()
            .unwrap(),
        "overlay"
    );
    assert_eq!(
        store
            .backend()
            .get(&cached.mask_key)
            .await
            .unwrap()
            .unwrap(),
        "mask"
    );

    let id = build_id(1);
    store.create_build(&header(id, "c1", 1)).await.unwrap();
    let changed = row(
        "a",
        Verdict::Changed(stats(Some(overlay_id))),
        Some(base),
        Some(head),
    );
    store
        .write_shard(&shard(id, 0, 1, vec![changed]))
        .await
        .unwrap();
    let report = store.fsck().await.unwrap();
    assert!(
        report.is_ok(),
        "overlay resolves through the diff cache: {:?}",
        report.errors
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_shards_blobs_and_reviews_stay_consistent() {
    const SHARDS: u32 = 16;
    const REVIEWS: u64 = 50;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_fs(dir.path()).await.unwrap();
    let id = build_id(1);
    store.create_build(&header(id, "c1", SHARDS)).await.unwrap();

    let writers: Vec<_> = (0..SHARDS)
        .map(|i| {
            let store = store.clone();
            tokio::spawn(async move {
                let shared = image(&store, "shared").await;
                let own = image(&store, &format!("story-{i}")).await;
                let rows = vec![
                    row(&format!("s{i}"), Verdict::New, None, Some(own)),
                    row(&format!("t{i}"), Verdict::New, None, Some(shared)),
                ];
                store.write_shard(&shard(id, i, SHARDS, rows)).await
            })
        })
        .collect();
    for writer in writers {
        writer.await.unwrap().unwrap();
    }
    let summary = store.finalize(&id, false, 5).await.unwrap();
    assert!(summary.is_complete());
    assert_eq!(summary.counts.total, 2 * SHARDS);

    let target = row("s0", Verdict::New, None, None);
    let reviewers: Vec<_> = (0..REVIEWS)
        .map(|i| {
            let store = store.clone();
            let event = review(i, id, Decision::Accept, &target);
            tokio::spawn(async move { store.append_review(&event).await })
        })
        .collect();
    for reviewer in reviewers {
        reviewer.await.unwrap().unwrap();
    }

    let reviews = store.reviews(&id).await.unwrap();
    assert_eq!(reviews.len(), REVIEWS as usize);
    assert!(reviews.windows(2).all(|w| w[0].id < w[1].id));
    let report = store.fsck().await.unwrap();
    assert!(report.is_ok(), "{:?}", report.errors);
    assert_eq!(report.builds_checked, 1);
    assert_eq!(report.reviews_checked, REVIEWS as usize);
    assert_eq!(report.blobs_checked, SHARDS as usize + 1);
}

#[tokio::test]
async fn crash_leftovers_are_ignored_by_baselines_and_fsck() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_fs(dir.path()).await.unwrap();
    let complete = build_id(1);
    first_build(&store, complete, "c1").await;

    image(&store, "orphan").await;
    let half = build_id(2);
    store.create_build(&header(half, "c1", 2)).await.unwrap();
    std::fs::write(dir.path().join(".tmp/01JCRASH.tmp"), b"partial").unwrap();

    let summary = store.finalize(&half, false, 1).await.unwrap();
    assert_eq!(summary.missing_shards, [0, 1]);
    assert!(
        !store
            .backend()
            .exists(&format!("builds/{half}/summary.json"))
            .await
            .unwrap()
    );
    assert_eq!(
        store.load_build(&half).await.unwrap().unwrap().status,
        BuildStatus::Incomplete
    );

    let git = fake_git(Some("feature/x"), &["c1"]);
    let view = store
        .resolve_baseline(&BaselineSelector::Auto, Some(&git))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(view.build, complete);
    let branch = BaselineSelector::Branch("feature/x".into());
    assert_eq!(
        store
            .resolve_baseline(&branch, None)
            .await
            .unwrap()
            .unwrap()
            .build,
        complete
    );
    assert!(matches!(
        store
            .resolve_baseline(&BaselineSelector::Build(half), None)
            .await,
        Err(StoreError::IncompleteBuild(_))
    ));

    let report = store.fsck().await.unwrap();
    assert!(report.is_ok(), "{:?}", report.errors);
    assert_eq!(report.builds_checked, 2);
    assert_eq!(report.blobs_checked, 4);
}

#[tokio::test]
async fn fsck_flags_missing_blobs_and_corrupt_documents() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_fs(dir.path()).await.unwrap();
    let id = build_id(1);
    let [a1, ..] = first_build(&store, id, "c1").await;

    remove(dir.path(), &Store::blob_key(&a1.blob));
    store
        .backend()
        .put_new(
            &format!("reviews/{id}/{}.json", EventId(Ulid::nil())),
            Bytes::from_static(b"{not json"),
        )
        .await
        .unwrap();
    let forged = build_id(2);
    store.create_build(&header(forged, "c2", 2)).await.unwrap();
    store
        .write_shard(&shard(forged, 0, 2, Vec::new()))
        .await
        .unwrap();
    let summary = store.finalize(&forged, false, 0).await.unwrap();
    store
        .backend()
        .put_new(
            &format!("builds/{forged}/summary.json"),
            Bytes::from(serde_json::to_vec(&summary).unwrap()),
        )
        .await
        .unwrap();

    let report = store.fsck().await.unwrap();
    assert!(!report.is_ok());
    let errors = report.errors.join("\n");
    assert!(
        errors.contains("finalized but shards [1] missing"),
        "{errors}"
    );
    assert!(
        errors.contains(&format!("missing blob {}", a1.blob)),
        "{errors}"
    );
    assert!(errors.contains("corrupt object"), "{errors}");
}

#[tokio::test]
async fn finalize_rejects_a_key_captured_by_two_shards() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_fs(dir.path()).await.unwrap();
    let id = build_id(1);
    let img = image(&store, "a").await;
    store.create_build(&header(id, "c1", 2)).await.unwrap();
    for index in 0..2 {
        let rows = vec![
            row("dup", Verdict::New, None, Some(img)),
            row(&format!("own{index}"), Verdict::New, None, Some(img)),
        ];
        store.write_shard(&shard(id, index, 2, rows)).await.unwrap();
    }
    match store.finalize(&id, false, 0).await {
        Err(StoreError::DuplicateKeys { build, keys }) => {
            assert_eq!((build, keys), (id, vec![key("dup")]));
        }
        other => panic!("expected DuplicateKeys, got {other:?}"),
    }
    assert!(
        !store
            .backend()
            .exists(&format!("builds/{id}/summary.json"))
            .await
            .unwrap()
    );
    let errors = store.fsck().await.unwrap().errors.join("\n");
    assert!(
        errors.contains(&format!("{} appears in more than one row", key("dup"))),
        "{errors}"
    );
}

#[tokio::test]
async fn pinned_baseline_ignores_reviews_that_arrive_later() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_fs(dir.path()).await.unwrap();
    let b1 = build_id(1);
    let [a1, b1img, _] = first_build(&store, b1, "c1").await;
    let b2 = build_id(2);
    let (a2, b2img) = (image(&store, "a2").await, image(&store, "b2").await);
    store.create_build(&header(b2, "c2", 1)).await.unwrap();
    let rows = vec![
        row("a", Verdict::Changed(stats(None)), Some(a1), Some(a2)),
        row("b", Verdict::Changed(stats(None)), Some(b1img), Some(b2img)),
    ];
    store
        .write_shard(&shard(b2, 0, 1, rows.clone()))
        .await
        .unwrap();
    store.finalize(&b2, false, 0).await.unwrap();
    let early = review(1, b2, Decision::Accept, &rows[0]);
    store.append_review(&early).await.unwrap();

    let at_start = store
        .resolve_baseline(&BaselineSelector::Build(b2), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(at_start.review_ids, [early.id]);
    let late = review(2, b2, Decision::Accept, &rows[1]);
    store.append_review(&late).await.unwrap();

    let pinned = store
        .resolve_baseline_pinned(&b2, &at_start.review_ids)
        .await
        .unwrap();
    assert_eq!(
        pinned, at_start,
        "a later review does not move a pinned baseline"
    );
    assert_eq!(pinned.images[&key("b")], b1img);
    let latest = store
        .resolve_baseline(&BaselineSelector::Build(b2), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.review_ids, [early.id, late.id]);
    assert_eq!(latest.images[&key("b")], b2img);
    assert_eq!(
        store
            .resolve_baseline_pinned(&b2, &[])
            .await
            .unwrap()
            .images,
        images(&[("a", a1), ("b", b1img)])
    );
}

#[tokio::test]
async fn baseline_rects_travel_with_the_image_they_were_captured_with() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_fs(dir.path()).await.unwrap();
    let rect = |x| Rect {
        x,
        y: 0,
        width: 4,
        height: 4,
    };
    let (old, fresh) = (image(&store, "old").await, image(&store, "fresh").await);
    let id = build_id(1);
    store.create_build(&header(id, "c1", 1)).await.unwrap();
    let carried = |story: &str, verdict: Verdict, head: Option<ImageRef>| SnapshotResult {
        ignore_rects: vec![rect(1)],
        baseline_ignore_rects: vec![rect(2)],
        ..row(story, verdict, Some(old), head)
    };
    let rows = vec![
        carried(
            "skipped",
            Verdict::Skipped {
                reason: SkipReason::Filtered,
            },
            None,
        ),
        carried(
            "tolerated",
            Verdict::Unchanged {
                tier: MatchTier::WithinTolerance,
            },
            Some(old),
        ),
        carried(
            "exact",
            Verdict::Unchanged {
                tier: MatchTier::PixelHash,
            },
            Some(old),
        ),
        carried("pending", Verdict::Changed(stats(None)), Some(fresh)),
        carried("accepted", Verdict::Changed(stats(None)), Some(fresh)),
        row(
            "bare",
            Verdict::Changed(stats(None)),
            Some(old),
            Some(fresh),
        ),
    ];
    store
        .write_shard(&shard(id, 0, 1, rows.clone()))
        .await
        .unwrap();
    store.finalize(&id, false, 0).await.unwrap();
    store
        .append_review(&review(1, id, Decision::Accept, &rows[4]))
        .await
        .unwrap();

    let view = store
        .resolve_baseline(&BaselineSelector::Build(id), None)
        .await
        .unwrap()
        .unwrap();
    let rects: Vec<(String, Vec<Rect>)> = view
        .ignore_rects
        .iter()
        .map(|(k, r)| (k.story_id.to_string(), r.clone()))
        .collect();
    assert_eq!(
        rects,
        [
            ("accepted".to_owned(), vec![rect(1)]),
            ("exact".to_owned(), vec![rect(1)]),
            ("pending".to_owned(), vec![rect(2)]),
            ("skipped".to_owned(), vec![rect(2)]),
            ("tolerated".to_owned(), vec![rect(2)]),
        ]
    );
    assert_eq!(view.images[&key("accepted")], fresh);
    assert_eq!(view.images[&key("tolerated")], old);
}

#[tokio::test]
async fn open_rejects_unknown_format_and_reopens_existing_store() {
    let dir = tempfile::tempdir().unwrap();
    Store::open_fs(dir.path()).await.unwrap();
    Store::open_fs(dir.path())
        .await
        .expect("reopen is idempotent");

    let other = tempfile::tempdir().unwrap();
    std::fs::write(
        other.path().join("store.json"),
        br#"{"schema":1,"format":2}"#,
    )
    .unwrap();
    assert!(matches!(
        Store::open_fs(other.path()).await,
        Err(StoreError::UnsupportedFormat(2))
    ));
}

#[tokio::test]
async fn pinned_baseline_fails_when_a_pinned_review_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_fs(dir.path()).await.unwrap();
    let id = build_id(1);
    let img = image(&store, "v1").await;
    let entry = row("a", Verdict::New, None, Some(img));
    store.create_build(&header(id, "c1", 1)).await.unwrap();
    store
        .write_shard(&shard(id, 0, 1, vec![entry]))
        .await
        .unwrap();
    store.finalize(&id, false, 0).await.unwrap();

    let missing = EventId(Ulid::from_parts(99, 99));
    assert!(matches!(
        store.resolve_baseline_pinned(&id, &[missing]).await,
        Err(StoreError::MissingReview { build, event }) if build == id && event == missing
    ));
}

fn remove(root: &Path, key: &str) {
    std::fs::remove_file(root.join(key)).unwrap();
}
