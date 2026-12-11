export type BuildStatus =
  | "incomplete"
  | "failed"
  | "passed"
  | "pending"
  | "accepted"
  | "rejected";

export type Decision = "accept" | "reject" | "reset";

export type RowDecision = "none" | "pending" | "accepted" | "rejected";

export interface GitInfo {
  commit: string | null;
  branch: string | null;
  pr: number | null;
  repo?: string | null;
  pr_head_sha?: string | null;
}

export interface StorybookInfo {
  source: string;
  index_version: number;
  story_count: number;
  story_list_hash?: string | null;
  known_story_list_hash?: string | null;
}

export interface EnvFingerprint {
  os: string;
  arch: string;
  browser: string;
  browser_version: string;
  storydiff_version: string;
}

export interface AcceptPolicy {
  auto_accept_changed?: boolean;
  auto_accept_new?: boolean;
  auto_accept_removed?: boolean;
}

export interface BuildHeader {
  schema: number;
  id: string;
  created_at: string;
  git: GitInfo;
  storybook: StorybookInfo;
  env: EnvFingerprint;
  baseline: string | null;
  baseline_reviews?: string[] | null;
  shard_count: number;
  accept_policy?: AcceptPolicy;
  [key: string]: unknown;
}

export interface Counts {
  total: number;
  unchanged: number;
  changed: number;
  new: number;
  removed: number;
  errored: number;
  skipped: number;
  hot_mismatch: number;
  unstable: number;
}

export interface BuildSummary {
  schema: number;
  build: string;
  shard_count: number;
  missing_shards: number[];
  counts: Counts;
  env_mismatch: boolean;
  duration_ms: number;
}

export interface ImageRef {
  blob: string;
  pixels: string;
  width: number;
  height: number;
  bytes: number;
}

export interface DimensionChange {
  base_width: number;
  base_height: number;
  head_width: number;
  head_height: number;
}

export interface DiffStats {
  diff_pixels: number;
  aa_pixels: number;
  sub_threshold_pixels: number;
  ignored_pixels: number;
  overflow_pixels: number;
  total_pixels: number;
  diff_ratio: number;
  max_delta: number;
  bbox?: unknown;
  regions?: unknown[];
  size_changed: boolean;
  dimension_change?: DimensionChange | null;
  overlay?: string | null;
  mask?: string | null;
}

export type Verdict =
  | ({ kind: "unchanged"; tier: string } & Record<string, unknown>)
  | ({ kind: "changed" } & DiffStats)
  | { kind: "new" }
  | { kind: "removed" }
  | ({ kind: "errored"; phase: string; message: string } & Record<string, unknown>)
  | ({ kind: "skipped"; reason: string } & Record<string, unknown>);

export interface SnapshotResult {
  key: string;
  title: string;
  name: string;
  import_path: string;
  verdict: Verdict;
  baseline: ImageRef | null;
  head: ImageRef | null;
  ignore_rects: unknown[];
  baseline_ignore_rects?: unknown[];
  hot_mismatch: boolean;
  unstable: boolean;
  truncated: boolean;
  capture_ms: number;
}

export interface ShardResult {
  schema: number;
  build: string;
  index: number;
  count: number;
  rows: SnapshotResult[];
}

export interface ReviewTarget {
  key: string;
  head: string | null;
}

export type ReviewScope =
  | { kind: "all" }
  | { kind: "targets"; targets: ReviewTarget[] };

export interface Reviewer {
  kind: "human" | "ci";
  name: string;
}

export interface ReviewEvent {
  schema: number;
  id: string;
  build: string;
  decision: Decision;
  scope: ReviewScope;
  reviewer: Reviewer;
  at: string;
  comment: string | null;
}

export interface LoadedBuild {
  header: BuildHeader;
  shards: ShardResult[];
  rows: SnapshotResult[];
  summary: BuildSummary | null;
  reviews: ReviewEvent[];
  status: BuildStatus;
}

export interface RowImageUrls {
  baseline: string | null;
  head: string | null;
  overlay: string | null;
  mask: string | null;
}

export interface ReviewRow extends SnapshotResult {
  story_id: string;
  mode: string;
  browser: string;
  decision: RowDecision;
  needs_review: boolean;
  urls: RowImageUrls;
}

export interface BuildDetail {
  header: BuildHeader;
  summary: BuildSummary | null;
  status: BuildStatus;
  counts: Counts;
  complete: boolean;
  reviews: ReviewEvent[];
  rows: ReviewRow[];
}

export interface BuildListItem {
  id: string;
  created_at: string;
  git: GitInfo;
  storybook: StorybookInfo;
  env: EnvFingerprint;
  baseline: string | null;
  status: BuildStatus;
  counts: Counts;
  env_mismatch: boolean;
  duration_ms: number | null;
  review_count: number;
  complete: boolean;
}

export interface GithubSyncResult {
  synced: boolean;
  state?: "pending" | "success" | "failure";
  status_id?: number | null;
  comment_id?: number | null;
  skipped_reason?: string;
  error?: string;
}

export interface WorkerEnv {
  BUCKET: R2Bucket;
  ASSETS?: Fetcher;
  STORE_PREFIX?: string;
  REVIEW_API_TOKEN?: string;
  READ_ONLY?: string;
  DEFAULT_REVIEWER?: string;
  GITHUB_TOKEN?: string;
  GITHUB_REPO?: string;
  GITHUB_CHECK_CONTEXT?: string;
  GITHUB_API_URL?: string;
  PUBLIC_URL?: string;
}
