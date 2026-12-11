use std::collections::BTreeMap;

use crate::SCHEMA_VERSION;
use crate::build::{AcceptPolicy, BuildHeader, BuildSummary, Counts, ShardResult};
use crate::id::{PixelHash, SnapshotKey};
use crate::result::{ImageRef, MatchTier, Rect, SnapshotResult, Verdict};
use crate::review::{BuildStatus, Decision, EffectiveDecision, ExitCode, ReviewEvent, ReviewScope};

fn initial_decision(row: &SnapshotResult, policy: AcceptPolicy) -> EffectiveDecision {
    let auto = match row.verdict {
        Verdict::Changed(_) => policy.auto_accept_changed,
        Verdict::New => policy.auto_accept_new,
        Verdict::Removed => policy.auto_accept_removed,
        _ => false,
    };
    if auto {
        EffectiveDecision::Accepted
    } else {
        EffectiveDecision::Pending
    }
}

fn targets_row(scope: &ReviewScope, row: &SnapshotResult) -> bool {
    let head: Option<PixelHash> = row.head.as_ref().map(|h| h.pixels);
    match scope {
        ReviewScope::All => true,
        ReviewScope::Targets(targets) => targets.iter().any(|t| t.key == row.key && t.head == head),
    }
}

/// Folds one build's review events, in `EventId` order, onto one of its rows.
pub fn effective_decision(
    row: &SnapshotResult,
    events: &[ReviewEvent],
    policy: AcceptPolicy,
) -> EffectiveDecision {
    if !row.verdict.needs_review() {
        return EffectiveDecision::NotRequired;
    }
    let initial = initial_decision(row, policy);
    let mut ordered: Vec<&ReviewEvent> = events
        .iter()
        .filter(|e| targets_row(&e.scope, row))
        .collect();
    ordered.sort_by_key(|e| e.id);
    ordered
        .into_iter()
        .fold(initial, |_, event| match event.decision {
            Decision::Accept => EffectiveDecision::Accepted,
            Decision::Reject => EffectiveDecision::Rejected,
            Decision::Reset => initial,
        })
}

/// The baseline image this row contributes to the next build, with the ignore rects captured
/// alongside that image: this run's for a stored capture or an exact match, else the carried
/// baseline's own.
pub fn effective_baseline<'a>(
    row: &'a SnapshotResult,
    events: &[ReviewEvent],
    policy: AcceptPolicy,
) -> Option<(ImageRef, &'a [Rect])> {
    let accepted = effective_decision(row, events, policy) == EffectiveDecision::Accepted;
    match row.verdict {
        Verdict::Changed(_) | Verdict::New if accepted => {
            row.head.map(|h| (h, &row.ignore_rects[..]))
        }
        Verdict::Removed if accepted => None,
        Verdict::Unchanged {
            tier: MatchTier::FileHash | MatchTier::PixelHash,
        } => row.baseline.map(|b| (b, &row.ignore_rects[..])),
        _ => row.baseline.map(|b| (b, &row.baseline_ignore_rects[..])),
    }
}

/// Keys that appear on more than one row, sorted, each listed once.
pub fn duplicate_snapshot_keys<'a>(
    rows: impl IntoIterator<Item = &'a SnapshotResult>,
) -> Vec<SnapshotKey> {
    let mut keys: Vec<&SnapshotKey> = rows.into_iter().map(|r| &r.key).collect();
    keys.sort_unstable();
    let mut dups: Vec<SnapshotKey> = keys
        .windows(2)
        .filter(|w| w[0] == w[1])
        .map(|w| w[0].clone())
        .collect();
    dups.dedup();
    dups
}

/// Counts rows from the header's own shards; shards of another build or layout are ignored.
pub fn compute_summary(
    header: &BuildHeader,
    shards: &[ShardResult],
    env_mismatch: bool,
    duration_ms: u64,
) -> BuildSummary {
    let mut by_index: BTreeMap<u32, &ShardResult> = BTreeMap::new();
    for shard in shards
        .iter()
        .filter(|s| s.build == header.id && s.count == header.shard_count && s.index < s.count)
    {
        by_index.entry(shard.index).or_insert(shard);
    }
    let mut counts = Counts::default();
    for row in by_index.values().flat_map(|s| &s.rows) {
        counts.total += 1;
        match row.verdict {
            Verdict::Unchanged { .. } => counts.unchanged += 1,
            Verdict::Changed(_) => counts.changed += 1,
            Verdict::New => counts.new += 1,
            Verdict::Removed => counts.removed += 1,
            Verdict::Errored(_) => counts.errored += 1,
            Verdict::Skipped { .. } => counts.skipped += 1,
        }
        counts.hot_mismatch += u32::from(row.hot_mismatch);
        counts.unstable += u32::from(row.unstable);
    }
    BuildSummary {
        schema: SCHEMA_VERSION,
        build: header.id,
        shard_count: header.shard_count,
        missing_shards: (0..header.shard_count)
            .filter(|i| !by_index.contains_key(i))
            .collect(),
        counts,
        env_mismatch,
        duration_ms,
    }
}

/// Precedence: incomplete, then failed, rejected, pending, accepted, passed.
pub fn build_status(
    summary: &BuildSummary,
    rows: &[SnapshotResult],
    events: &[ReviewEvent],
    policy: AcceptPolicy,
) -> BuildStatus {
    if summary.is_complete() {
        rows_status(rows, events, policy)
    } else {
        BuildStatus::Incomplete
    }
}

/// The status of a set of rows taken as a complete build.
pub fn rows_status(
    rows: &[SnapshotResult],
    events: &[ReviewEvent],
    policy: AcceptPolicy,
) -> BuildStatus {
    if rows
        .iter()
        .any(|r| matches!(r.verdict, Verdict::Errored(_)))
    {
        return BuildStatus::Failed;
    }
    let decisions: Vec<EffectiveDecision> = rows
        .iter()
        .map(|row| effective_decision(row, events, policy))
        .collect();
    let any = |d: EffectiveDecision| decisions.contains(&d);
    if any(EffectiveDecision::Rejected) {
        BuildStatus::Rejected
    } else if any(EffectiveDecision::Pending) {
        BuildStatus::Pending
    } else if any(EffectiveDecision::Accepted) {
        BuildStatus::Accepted
    } else {
        BuildStatus::Passed
    }
}

pub fn exit_code(status: BuildStatus, exit_zero_on_changes: bool) -> ExitCode {
    match status {
        BuildStatus::Passed | BuildStatus::Accepted => ExitCode::Passed,
        BuildStatus::Pending | BuildStatus::Rejected if exit_zero_on_changes => ExitCode::Passed,
        BuildStatus::Pending | BuildStatus::Rejected => ExitCode::ChangesPending,
        BuildStatus::Failed => ExitCode::StoryErrored,
        BuildStatus::Incomplete => ExitCode::Infrastructure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{EnvFingerprint, GitInfo, StorybookInfo};
    use crate::config::DiffOptions;
    use crate::id::{BlobId, Browser, BuildId, Digest, EventId, SnapshotKey};
    use crate::result::{CaptureError, CapturePhase, DiffStats, NavKind, SkipReason};
    use crate::review::{Decision, ReviewTarget, Reviewer, ReviewerKind};
    use chrono::DateTime;
    use ulid::Ulid;

    const BUILD: BuildId = BuildId(Ulid(7));

    fn effective_image(
        row: &SnapshotResult,
        events: &[ReviewEvent],
        policy: AcceptPolicy,
    ) -> Option<ImageRef> {
        effective_baseline(row, events, policy).map(|(image, _)| image)
    }

    fn image(seed: u8) -> ImageRef {
        ImageRef {
            blob: BlobId(Digest::from_bytes([seed; 32])),
            pixels: PixelHash(Digest::from_bytes([seed.wrapping_add(100); 32])),
            width: 100,
            height: 80,
            bytes: 1234,
        }
    }

    fn key(story: &str) -> SnapshotKey {
        format!("{story}@default@chromium").parse().unwrap()
    }

    fn stats() -> DiffStats {
        DiffStats {
            diff_pixels: 5,
            aa_pixels: 0,
            sub_threshold_pixels: 0,
            ignored_pixels: 0,
            overflow_pixels: 0,
            total_pixels: 8000,
            diff_ratio: 5.0 / 8000.0,
            max_delta: 1.0,
            bbox: None,
            regions: Vec::new(),
            size_changed: false,
            dimension_change: None,
            overlay: None,
            mask: None,
        }
    }

    fn row(story: &str, verdict: Verdict) -> SnapshotResult {
        let (baseline, head) = match verdict {
            Verdict::Unchanged { .. } => (Some(image(1)), Some(image(1))),
            Verdict::Changed(_) => (Some(image(1)), Some(image(2))),
            Verdict::New => (None, Some(image(2))),
            Verdict::Removed => (Some(image(1)), None),
            Verdict::Errored(_) | Verdict::Skipped { .. } => (Some(image(1)), None),
        };
        SnapshotResult {
            key: key(story),
            title: "Example".into(),
            name: "Default".into(),
            import_path: "./x.stories.ts".into(),
            verdict,
            baseline,
            head,
            ignore_rects: Vec::new(),
            baseline_ignore_rects: Vec::new(),
            hot_mismatch: false,
            unstable: false,
            truncated: false,
            capture_ms: 10,
        }
    }

    fn errored() -> Verdict {
        Verdict::Errored(CaptureError {
            phase: CapturePhase::Render,
            nav: NavKind::Hot,
            message: "boom".into(),
        })
    }

    fn event(seq: u128, decision: Decision, scope: ReviewScope) -> ReviewEvent {
        ReviewEvent {
            schema: SCHEMA_VERSION,
            id: EventId(Ulid(seq)),
            build: BUILD,
            decision,
            scope,
            reviewer: Reviewer {
                kind: ReviewerKind::Human,
                name: "r".into(),
            },
            at: DateTime::from_timestamp(0, 0).unwrap(),
            comment: None,
        }
    }

    fn target(row: &SnapshotResult) -> ReviewScope {
        ReviewScope::Targets(vec![ReviewTarget {
            key: row.key.clone(),
            head: row.head.map(|h| h.pixels),
        }])
    }

    const NO_AUTO: AcceptPolicy = AcceptPolicy {
        auto_accept_changed: false,
        auto_accept_new: false,
        auto_accept_removed: false,
    };

    #[test]
    fn unreviewable_rows_ignore_events() {
        let accept_all = [event(1, Decision::Accept, ReviewScope::All)];
        for verdict in [
            Verdict::Unchanged {
                tier: MatchTier::FileHash,
            },
            errored(),
            Verdict::Skipped {
                reason: SkipReason::Disabled,
            },
        ] {
            let r = row("a--b", verdict);
            assert_eq!(
                effective_decision(&r, &accept_all, NO_AUTO),
                EffectiveDecision::NotRequired
            );
            assert_eq!(effective_image(&r, &accept_all, NO_AUTO), r.baseline);
        }
    }

    #[test]
    fn decision_transitions_follow_event_order() {
        let r = row("a--b", Verdict::Changed(stats()));
        let t = target(&r);
        let cases: [(&[(u128, Decision)], EffectiveDecision); 6] = [
            (&[], EffectiveDecision::Pending),
            (&[(1, Decision::Accept)], EffectiveDecision::Accepted),
            (&[(1, Decision::Reject)], EffectiveDecision::Rejected),
            (
                &[(1, Decision::Accept), (2, Decision::Reset)],
                EffectiveDecision::Pending,
            ),
            (
                &[(2, Decision::Accept), (1, Decision::Reject)],
                EffectiveDecision::Accepted,
            ),
            (
                &[(1, Decision::Reject), (2, Decision::Accept)],
                EffectiveDecision::Accepted,
            ),
        ];
        for (steps, expected) in cases {
            let events: Vec<_> = steps
                .iter()
                .map(|&(seq, d)| event(seq, d, t.clone()))
                .collect();
            assert_eq!(
                effective_decision(&r, &events, NO_AUTO),
                expected,
                "{steps:?}"
            );
        }
    }

    #[test]
    fn stale_pinned_hash_does_not_match() {
        let r = row("a--b", Verdict::Changed(stats()));
        let stale = ReviewScope::Targets(vec![ReviewTarget {
            key: r.key.clone(),
            head: Some(image(9).pixels),
        }]);
        let events = [event(1, Decision::Accept, stale)];
        assert_eq!(
            effective_decision(&r, &events, NO_AUTO),
            EffectiveDecision::Pending
        );
        assert_eq!(effective_image(&r, &events, NO_AUTO), r.baseline);
    }

    #[test]
    fn target_for_other_key_does_not_match() {
        let r = row("a--b", Verdict::Changed(stats()));
        let other = row("c--d", Verdict::Changed(stats()));
        let events = [event(1, Decision::Accept, target(&other))];
        assert_eq!(
            effective_decision(&r, &events, NO_AUTO),
            EffectiveDecision::Pending
        );
    }

    #[test]
    fn removed_target_pins_absent_head() {
        let r = row("a--b", Verdict::Removed);
        let pinned_to_pixels = ReviewScope::Targets(vec![ReviewTarget {
            key: r.key.clone(),
            head: Some(image(1).pixels),
        }]);
        assert_eq!(
            effective_decision(&r, &[event(1, Decision::Accept, pinned_to_pixels)], NO_AUTO),
            EffectiveDecision::Pending
        );
        assert_eq!(
            effective_decision(&r, &[event(1, Decision::Accept, target(&r))], NO_AUTO),
            EffectiveDecision::Accepted
        );
    }

    #[test]
    fn effective_image_per_verdict() {
        let accept = |r: &SnapshotResult| vec![event(1, Decision::Accept, target(r))];
        let reject = |r: &SnapshotResult| vec![event(1, Decision::Reject, target(r))];

        let changed = row("a--b", Verdict::Changed(stats()));
        assert_eq!(effective_image(&changed, &[], NO_AUTO), Some(image(1)));
        assert_eq!(
            effective_image(&changed, &accept(&changed), NO_AUTO),
            Some(image(2))
        );
        assert_eq!(
            effective_image(&changed, &reject(&changed), NO_AUTO),
            Some(image(1))
        );

        let new = row("a--b", Verdict::New);
        assert_eq!(effective_image(&new, &[], NO_AUTO), None);
        assert_eq!(
            effective_image(&new, &accept(&new), NO_AUTO),
            Some(image(2))
        );

        let removed = row("a--b", Verdict::Removed);
        assert_eq!(effective_image(&removed, &[], NO_AUTO), Some(image(1)));
        assert_eq!(effective_image(&removed, &accept(&removed), NO_AUTO), None);

        let unchanged = row(
            "a--b",
            Verdict::Unchanged {
                tier: MatchTier::PixelHash,
            },
        );
        assert_eq!(effective_image(&unchanged, &[], NO_AUTO), Some(image(1)));
    }

    #[test]
    fn baseline_rects_follow_the_image_they_were_captured_with() {
        let rect = |x| Rect {
            x,
            y: 0,
            width: 1,
            height: 1,
        };
        let with_rects = |verdict| SnapshotResult {
            ignore_rects: vec![rect(1)],
            baseline_ignore_rects: vec![rect(2)],
            ..row("a--b", verdict)
        };
        let rects_of = |r: &SnapshotResult, events: &[ReviewEvent]| {
            effective_baseline(r, events, NO_AUTO).map(|(_, rects)| rects.to_vec())
        };
        let changed = with_rects(Verdict::Changed(stats()));
        let accept = [event(1, Decision::Accept, target(&changed))];
        assert_eq!(rects_of(&changed, &accept), Some(vec![rect(1)]));
        assert_eq!(rects_of(&changed, &[]), Some(vec![rect(2)]));
        let new = with_rects(Verdict::New);
        let accept_new = [event(1, Decision::Accept, target(&new))];
        assert_eq!(rects_of(&new, &accept_new), Some(vec![rect(1)]));
        for tier in [MatchTier::FileHash, MatchTier::PixelHash] {
            let exact = with_rects(Verdict::Unchanged { tier });
            assert_eq!(rects_of(&exact, &[]), Some(vec![rect(1)]));
        }
        for verdict in [
            Verdict::Unchanged {
                tier: MatchTier::WithinTolerance,
            },
            Verdict::Skipped {
                reason: SkipReason::Filtered,
            },
            errored(),
        ] {
            assert_eq!(rects_of(&with_rects(verdict), &[]), Some(vec![rect(2)]));
        }
    }

    #[test]
    fn auto_accept_policy_and_reset() {
        let policy = AcceptPolicy {
            auto_accept_changed: false,
            auto_accept_new: true,
            auto_accept_removed: true,
        };
        let new = row("a--b", Verdict::New);
        assert_eq!(
            effective_decision(&new, &[], policy),
            EffectiveDecision::Accepted
        );
        let rejected_then_reset = [
            event(1, Decision::Reject, target(&new)),
            event(2, Decision::Reset, target(&new)),
        ];
        assert_eq!(
            effective_decision(&new, &rejected_then_reset[..1], policy),
            EffectiveDecision::Rejected
        );
        assert_eq!(
            effective_decision(&new, &rejected_then_reset, policy),
            EffectiveDecision::Accepted
        );
        let removed = row("a--b", Verdict::Removed);
        assert_eq!(effective_image(&removed, &[], policy), None);
        let changed = row("a--b", Verdict::Changed(stats()));
        assert_eq!(
            effective_decision(&changed, &[], policy),
            EffectiveDecision::Pending
        );
        assert_eq!(
            effective_decision(&changed, &[], AcceptPolicy::auto_all()),
            EffectiveDecision::Accepted
        );
        assert_eq!(
            effective_image(&changed, &[], AcceptPolicy::auto_all()),
            Some(image(2))
        );
    }

    fn header(shard_count: u32) -> BuildHeader {
        BuildHeader {
            schema: SCHEMA_VERSION,
            id: BUILD,
            created_at: DateTime::from_timestamp(0, 0).unwrap(),
            git: GitInfo::default(),
            storybook: StorybookInfo {
                source: "s".into(),
                index_version: 5,
                story_count: 0,
                story_list_hash: None,
                known_story_list_hash: None,
            },
            env: EnvFingerprint {
                os: "linux".into(),
                arch: "x86_64".into(),
                browser: Browser::Chromium,
                browser_version: "1".into(),
                storydiff_version: "0.1.0".into(),
            },
            baseline: None,
            baseline_reviews: None,
            shard_count,
            diff: DiffOptions::default(),
            accept_policy: AcceptPolicy::default(),
            filter: Default::default(),
        }
    }

    fn shard(index: u32, count: u32, rows: Vec<SnapshotResult>) -> ShardResult {
        ShardResult {
            schema: SCHEMA_VERSION,
            build: BUILD,
            index,
            count,
            rows,
        }
    }

    #[test]
    fn duplicate_keys_are_listed_once() {
        let unchanged = || Verdict::Unchanged {
            tier: MatchTier::FileHash,
        };
        let rows = [
            row("c--d", unchanged()),
            row("a--b", unchanged()),
            row("c--d", Verdict::New),
            row("e--f", unchanged()),
            row("c--d", unchanged()),
            row("a--b", unchanged()),
        ];
        assert_eq!(duplicate_snapshot_keys(&rows), [key("a--b"), key("c--d")]);
        assert!(duplicate_snapshot_keys(&rows[..2]).is_empty());
    }

    #[test]
    fn summary_counts_and_missing_shards() {
        let mut flaky = row("e--f", Verdict::New);
        flaky.unstable = true;
        flaky.hot_mismatch = true;
        let shards = [
            shard(
                0,
                3,
                vec![
                    row(
                        "a--b",
                        Verdict::Unchanged {
                            tier: MatchTier::FileHash,
                        },
                    ),
                    row("c--d", Verdict::Changed(stats())),
                ],
            ),
            shard(2, 3, vec![flaky, row("g--h", errored())]),
            shard(1, 2, vec![row("x--y", Verdict::Removed)]),
            ShardResult {
                build: BuildId(Ulid(99)),
                ..shard(1, 3, vec![row("x--y", Verdict::Removed)])
            },
        ];
        let summary = compute_summary(&header(3), &shards, true, 500);
        assert_eq!(summary.schema, SCHEMA_VERSION);
        assert_eq!(summary.missing_shards, [1]);
        assert!(!summary.is_complete());
        assert_eq!(
            summary.counts,
            Counts {
                total: 4,
                unchanged: 1,
                changed: 1,
                new: 1,
                removed: 0,
                errored: 1,
                skipped: 0,
                hot_mismatch: 1,
                unstable: 1,
            }
        );
        assert!(summary.env_mismatch);
        assert_eq!(summary.duration_ms, 500);
    }

    fn status_of(rows: Vec<SnapshotResult>, events: &[ReviewEvent]) -> BuildStatus {
        let summary = compute_summary(&header(1), &[shard(0, 1, rows.clone())], false, 0);
        build_status(&summary, &rows, events, NO_AUTO)
    }

    #[test]
    fn build_status_precedence() {
        let unchanged = row(
            "a--b",
            Verdict::Unchanged {
                tier: MatchTier::FileHash,
            },
        );
        let changed = row("c--d", Verdict::Changed(stats()));
        let new = row("e--f", Verdict::New);
        let accept_changed = event(1, Decision::Accept, target(&changed));
        let reject_changed = event(1, Decision::Reject, target(&changed));
        let accept_all = event(2, Decision::Accept, ReviewScope::All);

        let incomplete = compute_summary(&header(2), &[shard(0, 2, vec![])], false, 0);
        assert_eq!(
            build_status(&incomplete, &[], &[], NO_AUTO),
            BuildStatus::Incomplete
        );
        assert_eq!(status_of(vec![unchanged.clone()], &[]), BuildStatus::Passed);
        assert_eq!(status_of(vec![], &[]), BuildStatus::Passed);
        assert_eq!(
            status_of(vec![unchanged.clone(), changed.clone()], &[]),
            BuildStatus::Pending
        );
        assert_eq!(
            status_of(vec![changed.clone()], std::slice::from_ref(&accept_changed)),
            BuildStatus::Accepted
        );
        assert_eq!(
            status_of(
                vec![changed.clone(), new.clone()],
                std::slice::from_ref(&accept_changed)
            ),
            BuildStatus::Pending
        );
        assert_eq!(
            status_of(
                vec![changed.clone(), new.clone()],
                std::slice::from_ref(&reject_changed)
            ),
            BuildStatus::Rejected
        );
        assert_eq!(
            status_of(
                vec![changed.clone(), new.clone()],
                std::slice::from_ref(&accept_all)
            ),
            BuildStatus::Accepted
        );
        assert_eq!(
            status_of(vec![changed.clone(), row("g--h", errored())], &[accept_all]),
            BuildStatus::Failed
        );
    }

    #[test]
    fn exit_codes() {
        use BuildStatus::*;
        let cases = [
            (Passed, false, ExitCode::Passed),
            (Accepted, false, ExitCode::Passed),
            (Pending, false, ExitCode::ChangesPending),
            (Rejected, false, ExitCode::ChangesPending),
            (Pending, true, ExitCode::Passed),
            (Rejected, true, ExitCode::Passed),
            (Failed, false, ExitCode::StoryErrored),
            (Failed, true, ExitCode::StoryErrored),
            (Incomplete, false, ExitCode::Infrastructure),
            (Incomplete, true, ExitCode::Infrastructure),
        ];
        for (status, zero, expected) in cases {
            assert_eq!(exit_code(status, zero), expected, "{status:?} {zero}");
        }
        assert_eq!(ExitCode::Infrastructure as u8, 4);
    }
}
