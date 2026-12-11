import type {
  AcceptPolicy,
  BuildDetail,
  BuildHeader,
  BuildListItem,
  BuildStatus,
  BuildSummary,
  Counts,
  LoadedBuild,
  ReviewEvent,
  ReviewRow,
  ReviewScope,
  RowDecision,
  RowImageUrls,
  ShardResult,
  SnapshotResult,
  Verdict,
} from "./types.ts";

export const SCHEMA_VERSION = 1;

export function verdictNeedsReview(verdict: Verdict): boolean {
  return verdict.kind === "changed" || verdict.kind === "new" || verdict.kind === "removed";
}

function initialDecision(verdict: Verdict, policy?: AcceptPolicy): "accepted" | "pending" {
  const auto =
    (verdict.kind === "changed" && Boolean(policy?.auto_accept_changed)) ||
    (verdict.kind === "new" && Boolean(policy?.auto_accept_new)) ||
    (verdict.kind === "removed" && Boolean(policy?.auto_accept_removed));
  return auto ? "accepted" : "pending";
}

function targetsRow(scope: ReviewScope, row: SnapshotResult): boolean {
  if (scope.kind === "all") return true;
  const head = row.head?.pixels ?? null;
  return scope.targets.some((t) => t.key === row.key && (t.head ?? null) === head);
}

/** Exact port of `storydiff_core::fold::effective_decision`. */
export function effectiveDecision(
  row: SnapshotResult,
  events: readonly ReviewEvent[],
  policy?: AcceptPolicy,
): RowDecision {
  if (!verdictNeedsReview(row.verdict)) return "none";
  const initial = initialDecision(row.verdict, policy);
  const matching = events
    .filter((event) => targetsRow(event.scope, row))
    .slice()
    .sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  let decision: "accepted" | "rejected" | "pending" = initial;
  for (const event of matching) {
    if (event.decision === "accept") decision = "accepted";
    else if (event.decision === "reject") decision = "rejected";
    else if (event.decision === "reset") decision = initial;
  }
  return decision;
}

export function computeSummary(
  header: BuildHeader,
  shards: readonly ShardResult[],
  envMismatch = false,
  durationMs = 0,
): BuildSummary {
  const byIndex = new Map<number, ShardResult>();
  for (const shard of shards) {
    if (
      shard.build === header.id &&
      shard.count === header.shard_count &&
      shard.index >= 0 &&
      shard.index < shard.count &&
      !byIndex.has(shard.index)
    ) {
      byIndex.set(shard.index, shard);
    }
  }
  const counts: Counts = {
    total: 0,
    unchanged: 0,
    changed: 0,
    new: 0,
    removed: 0,
    errored: 0,
    skipped: 0,
    hot_mismatch: 0,
    unstable: 0,
  };
  const ordered = [...byIndex.entries()].sort((a, b) => a[0] - b[0]);
  for (const [, shard] of ordered) {
    for (const row of shard.rows) {
      counts.total += 1;
      switch (row.verdict.kind) {
        case "unchanged":
          counts.unchanged += 1;
          break;
        case "changed":
          counts.changed += 1;
          break;
        case "new":
          counts.new += 1;
          break;
        case "removed":
          counts.removed += 1;
          break;
        case "errored":
          counts.errored += 1;
          break;
        case "skipped":
          counts.skipped += 1;
          break;
      }
      if (row.hot_mismatch) counts.hot_mismatch += 1;
      if (row.unstable) counts.unstable += 1;
    }
  }
  const missing: number[] = [];
  for (let i = 0; i < header.shard_count; i++) {
    if (!byIndex.has(i)) missing.push(i);
  }
  return {
    schema: SCHEMA_VERSION,
    build: header.id,
    shard_count: header.shard_count,
    missing_shards: missing,
    counts,
    env_mismatch: envMismatch,
    duration_ms: durationMs,
  };
}

export function rowsStatus(
  rows: readonly SnapshotResult[],
  events: readonly ReviewEvent[],
  policy?: AcceptPolicy,
): BuildStatus {
  if (rows.some((row) => row.verdict.kind === "errored")) {
    return "failed";
  }
  const decisions = rows.map((row) => effectiveDecision(row, events, policy));
  if (decisions.includes("rejected")) return "rejected";
  if (decisions.includes("pending")) return "pending";
  if (decisions.includes("accepted")) return "accepted";
  return "passed";
}

export function buildStatus(
  summary: BuildSummary,
  rows: readonly SnapshotResult[],
  events: readonly ReviewEvent[],
  policy?: AcceptPolicy,
): BuildStatus {
  if (summary.missing_shards.length > 0) return "incomplete";
  return rowsStatus(rows, events, policy);
}

export function parseSnapshotKey(key: string): { story_id: string; mode: string; browser: string } | null {
  const parts = key.split("@");
  if (parts.length !== 3) return null;
  const [story_id, mode, browser] = parts;
  if (!story_id || !mode || !browser) return null;
  return { story_id, mode, browser };
}

function rowUrls(row: SnapshotResult): RowImageUrls {
  const blobUrl = (id?: string | null) => (id ? `/api/blobs/${id}` : null);
  const overlay = row.verdict.kind === "changed" ? blobUrl(row.verdict.overlay) : null;
  const mask = row.verdict.kind === "changed" ? blobUrl(row.verdict.mask) : null;
  return {
    baseline: blobUrl(row.baseline?.blob),
    head: blobUrl(row.head?.blob),
    overlay,
    mask,
  };
}

export function buildDetail(build: LoadedBuild): BuildDetail {
  const summary = build.summary ?? computeSummary(build.header, build.shards);
  const rows: ReviewRow[] = build.rows.map((row) => {
    const parsed = parseSnapshotKey(row.key) ?? {
      story_id: row.key,
      mode: "default",
      browser: "chromium",
    };
    return {
      ...row,
      story_id: parsed.story_id,
      mode: parsed.mode,
      browser: parsed.browser,
      decision: effectiveDecision(row, build.reviews, build.header.accept_policy),
      needs_review: verdictNeedsReview(row.verdict),
      urls: rowUrls(row),
    };
  });
  return {
    header: build.header,
    summary: build.summary,
    status: build.status,
    counts: summary.counts,
    complete: build.summary !== null,
    reviews: build.reviews,
    rows,
  };
}

export function buildListItem(build: LoadedBuild): BuildListItem {
  const summary = build.summary ?? computeSummary(build.header, build.shards);
  return {
    id: build.header.id,
    created_at: build.header.created_at,
    git: build.header.git,
    storybook: build.header.storybook,
    env: build.header.env,
    baseline: build.header.baseline,
    status: build.status,
    counts: summary.counts,
    env_mismatch: build.summary?.env_mismatch ?? false,
    duration_ms: build.summary?.duration_ms ?? null,
    review_count: build.reviews.length,
    complete: build.summary !== null,
  };
}
