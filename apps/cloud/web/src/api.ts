export type BuildStatus =
  | "incomplete"
  | "failed"
  | "passed"
  | "pending"
  | "accepted"
  | "rejected";

export type Decision = "accept" | "reject" | "reset";
export type RowDecision = "none" | "pending" | "accepted" | "rejected";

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

export interface DiffRegion {
  x: number;
  y: number;
  width: number;
  height: number;
  pixels?: number;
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
  bbox?: DiffRegion | null;
  regions?: DiffRegion[];
  size_changed: boolean;
  dimension_change?: DimensionChange | null;
  overlay?: string | null;
  mask?: string | null;
}

export type Verdict =
  | { kind: "unchanged"; tier: string }
  | ({ kind: "changed" } & DiffStats)
  | { kind: "new" }
  | { kind: "removed" }
  | { kind: "errored"; phase: string; message: string }
  | { kind: "skipped"; reason: string };

export interface ImageRef {
  blob: string;
  pixels: string;
  width: number;
  height: number;
  bytes: number;
}

export interface ReviewRow {
  key: string;
  story_id: string;
  mode: string;
  browser: string;
  title: string;
  name: string;
  import_path: string;
  verdict: Verdict;
  baseline: ImageRef | null;
  head: ImageRef | null;
  ignore_rects: DiffRegion[];
  hot_mismatch: boolean;
  unstable: boolean;
  truncated: boolean;
  capture_ms: number;
  decision: RowDecision;
  needs_review: boolean;
  urls: {
    baseline: string | null;
    head: string | null;
    overlay: string | null;
    mask: string | null;
  };
}

export interface ReviewEvent {
  schema: number;
  id: string;
  build: string;
  decision: Decision;
  scope: { kind: "all" } | { kind: "targets"; targets: Array<{ key: string; head: string | null }> };
  reviewer: { kind: "human" | "ci"; name: string };
  at: string;
  comment: string | null;
}

export interface BuildHeader {
  id: string;
  created_at: string;
  git: {
    commit: string | null;
    branch: string | null;
    pr: number | null;
    repo?: string | null;
    pr_head_sha?: string | null;
  };
  storybook: {
    source: string;
    index_version: number;
    story_count: number;
  };
  env: {
    os: string;
    arch: string;
    browser: string;
    browser_version: string;
    storydiff_version: string;
  };
  baseline: string | null;
  shard_count: number;
}

export interface BuildSummary {
  build: string;
  shard_count: number;
  missing_shards: number[];
  counts: Counts;
  env_mismatch: boolean;
  duration_ms: number;
}

export interface ProjectSummary {
  id: string;
  owner: string;
  name: string;
  full_name: string;
  is_private: boolean;
  default_branch: string;
  installation_id: number | null;
  token_prefix: string;
  check_context: string;
  created_at: string;
  latest_build?: {
    id: string;
    status: BuildStatus;
    branch: string | null;
    pr_number: number | null;
    counts: Counts | null;
    created_at: string;
  } | null;
}

export interface ProjectDetailResponse {
  project: ProjectSummary;
  permissions: { canReview: boolean; canManage: boolean; isAdmin: boolean };
  cloud_url: string;
  install_url: string | null;
}

export interface BuildListItem {
  id: string;
  created_at: string;
  branch: string | null;
  commit_sha: string | null;
  pr_number: number | null;
  pr_head_sha: string | null;
  baseline_id: string | null;
  status: BuildStatus;
  counts: Partial<Counts>;
  duration_ms: number | null;
  review_count: number;
  complete: boolean;
  check_run_id: number | null;
  comment_id: number | null;
  github_sync_status?: string | null;
  github_sync_error?: string | null;
}

export interface BuildDetailResponse {
  header: BuildHeader;
  summary: BuildSummary | null;
  status: BuildStatus;
  counts: Counts;
  complete: boolean;
  reviews: ReviewEvent[];
  rows: ReviewRow[];
  github_sync_status?: string | null;
  github_sync_error?: string | null;
  permissions: { canReview: boolean; canManage: boolean; isAdmin: boolean };
}

export interface GithubSyncResult {
  synced: boolean;
  mode?: "check_run" | "commit_status";
  state?: "pending" | "success" | "failure";
  check_run_id?: number | null;
  status_id?: number | null;
  comment_id?: number | null;
  skipped_reason?: string;
  error?: string;
}

export interface ReviewResponse {
  event: ReviewEvent;
  build: Omit<BuildDetailResponse, "permissions">;
  github: GithubSyncResult;
}

export interface MeResponse {
  user: {
    github_id: number;
    login: string;
    name: string | null;
    avatar_url: string | null;
  } | null;
  oauth_enabled: boolean;
  github_app_slug: string;
  github_app_install_url: string | null;
}

export interface ConnectableRepo {
  full_name: string;
  owner: string;
  name: string;
  private: boolean;
  default_branch: string;
  installation_id: number | null;
  installed: boolean;
  can_admin: boolean;
  connected: boolean;
}

export interface ConnectProjectResponse {
  project: ProjectSummary;
  project_token: string;
  cloud_url: string;
}

export class ApiError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

async function requestJson<T>(url: string, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers);
  if (init.method && init.method !== "GET" && init.method !== "HEAD") {
    headers.set("X-Storydiff-Request", "1");
    if (init.body && !headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json");
    }
  }
  const res = await fetch(url, { ...init, headers, credentials: "same-origin" });
  const text = await res.text();
  let data: unknown = null;
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = { error: text };
    }
  }
  if (!res.ok) {
    const msg =
      data && typeof data === "object" && "error" in data && typeof data.error === "string"
        ? data.error
        : `HTTP ${res.status}`;
    throw new ApiError(res.status, msg);
  }
  return data as T;
}

export function workflowYamlSnippet(cloudUrl: string): string {
  return `name: Visual Regression

on:
  push:
    branches: [main]
  pull_request:

jobs:
  storydiff:
    # Fork PRs do not receive repository secrets; skip them rather than using pull_request_target.
    if: github.event_name == 'push' || github.event.pull_request.head.repo.full_name == github.repository
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0

      - uses: fazulk/storydiff@v0.3.0
        with:
          storybook-build-cmd: npm ci && npm run build-storybook
          project-token: \${{ secrets.STORYDIFF_PROJECT_TOKEN }}
          cloud-url: ${cloudUrl}
`;
}

export const api = {
  me: () => requestJson<MeResponse>("/api/me"),
  logout: () => requestJson<{ ok: boolean }>("/auth/logout", { method: "POST" }),
  listProjects: () => requestJson<{ projects: ProjectSummary[] }>("/api/projects"),
  availableRepos: () =>
    requestJson<{ repos: ConnectableRepo[]; install_url: string | null }>(
      "/api/github/available-repos",
    ),
  connectProject: (owner: string, name: string) =>
    requestJson<ConnectProjectResponse>("/api/projects", {
      method: "POST",
      body: JSON.stringify({ owner, name }),
    }),
  getProject: (owner: string, repo: string) =>
    requestJson<ProjectDetailResponse>(
      `/api/projects/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}`,
    ),
  deleteProject: (owner: string, repo: string) =>
    requestJson<{ deleted: boolean }>(
      `/api/projects/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}`,
      { method: "DELETE" },
    ),
  rotateToken: (owner: string, repo: string) =>
    requestJson<{ project_token: string; token_prefix: string }>(
      `/api/projects/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/rotate-token`,
      { method: "POST" },
    ),
  syncProject: (owner: string, repo: string) =>
    requestJson<{ synced: number; installation_id: number | null }>(
      `/api/projects/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/sync`,
      { method: "POST" },
    ),
  listBuilds: (
    owner: string,
    repo: string,
    params: { status?: string; branch?: string; pr?: string } = {},
  ) => {
    const qs = new URLSearchParams();
    if (params.status && params.status !== "all") qs.set("status", params.status);
    if (params.branch) qs.set("branch", params.branch);
    if (params.pr) qs.set("pr", params.pr);
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    return requestJson<{ builds: BuildListItem[] }>(
      `/api/projects/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/builds${suffix}`,
    );
  },
  getBuild: (owner: string, repo: string, buildId: string) =>
    requestJson<BuildDetailResponse>(
      `/api/projects/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/builds/${encodeURIComponent(buildId)}`,
    ),
  submitReview: (
    owner: string,
    repo: string,
    buildId: string,
    payload: { decision: Decision; all?: boolean; keys?: string[]; comment?: string },
  ) =>
    requestJson<ReviewResponse>(
      `/api/projects/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/builds/${encodeURIComponent(buildId)}/reviews`,
      { method: "POST", body: JSON.stringify(payload) },
    ),
  syncBuildGithub: (owner: string, repo: string, buildId: string) =>
    requestJson<{ github: GithubSyncResult }>(
      `/api/projects/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/builds/${encodeURIComponent(buildId)}/sync-github`,
      { method: "POST" },
    ),
  resolveLegacyBuild: (buildId: string) =>
    requestJson<{ owner: string; name: string; build_id: string }>(
      `/api/builds/${encodeURIComponent(buildId)}/resolve`,
    ),
};
