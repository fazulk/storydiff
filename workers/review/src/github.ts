import { buildDetail, computeSummary, effectiveDecision } from "./fold.ts";
import type { BuildStatus, GithubSyncResult, LoadedBuild, SnapshotResult } from "./types.ts";

export const STICKY_MARKER = "<!-- storydiff:pr-comment -->";
const MAX_REPORT_ROWS = 50;
const COMMENT_PAGE_SIZE = 100;
const STATUS_DESC_LIMIT = 140;
const REPO_RE = /^[A-Za-z0-9._-]+\/[A-Za-z0-9._-]+$/;
const SHA_RE = /^[0-9a-fA-F]{40}$|^[0-9a-fA-F]{64}$/;

export function isValidRepo(repo: string): boolean {
  if (!REPO_RE.test(repo)) return false;
  const [owner, name] = repo.split("/");
  return owner !== "." && owner !== ".." && name !== "." && name !== "..";
}

export function commitStatusState(status: BuildStatus): "pending" | "success" | "failure" {
  switch (status) {
    case "passed":
    case "accepted":
      return "success";
    case "pending":
    case "incomplete":
      return "pending";
    case "rejected":
    case "failed":
      return "failure";
  }
}

function plural(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

function countDecisions(build: LoadedBuild) {
  let pending = 0;
  let accepted = 0;
  let rejected = 0;
  for (const row of build.rows) {
    const d = effectiveDecision(row, build.reviews, build.header.accept_policy);
    if (d === "pending") pending++;
    else if (d === "accepted") accepted++;
    else if (d === "rejected") rejected++;
  }
  return { pending, accepted, rejected, reviewable: pending + accepted + rejected };
}

export function headline(build: LoadedBuild): string {
  const summary = build.summary ?? computeSummary(build.header, build.shards);
  const { pending, accepted, rejected, reviewable } = countDecisions(build);
  switch (build.status) {
    case "incomplete": {
      const shards = summary.missing_shards.join(", ");
      const label = summary.missing_shards.length === 1 ? "shard" : "shards";
      return `Waiting for ${label} ${shards}.`;
    }
    case "failed": {
      const err = plural(summary.counts.errored, "snapshot", "snapshots");
      if (pending > 0) return `${err} errored, and ${plural(pending, "change needs", "changes need")} review.`;
      if (rejected > 0) return `${err} errored, and ${plural(rejected, "change is", "changes are")} rejected.`;
      return `${err} errored.`;
    }
    case "rejected":
      return `${rejected} of ${plural(reviewable, "change", "changes")} rejected.`;
    case "pending":
      return `${pending} of ${plural(reviewable, "change needs", "changes need")} review.`;
    case "accepted":
      return `All ${plural(accepted, "change", "changes")} accepted.`;
    case "passed":
      return `No visual changes in ${plural(summary.counts.total, "snapshot", "snapshots")}.`;
  }
}

export function statusDescription(build: LoadedBuild): string {
  const text = `storydiff ${build.status}: ${headline(build).replace(/\.$/, "")}`;
  return text.length > STATUS_DESC_LIMIT ? text.slice(0, STATUS_DESC_LIMIT) : text;
}

function escapeCell(text: string): string {
  return text
    .replaceAll("\\", "\\\\")
    .replaceAll("|", "\\|")
    .replaceAll("`", "\\`")
    .replaceAll("[", "\\[")
    .replaceAll("]", "\\]")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replace(/\r?\n/g, " ");
}

function formatDuration(ms: number): string {
  if (ms < 1000) return `${ms} ms`;
  return `${(ms / 1000).toFixed(1)} s`;
}

function verdictText(row: SnapshotResult): string {
  const v = row.verdict;
  if (v.kind === "changed") {
    const pct = (v.diff_ratio * 100).toFixed(3);
    const base = `changed, ${v.diff_pixels} px (${pct}%)`;
    if (v.dimension_change) {
      const d = v.dimension_change;
      return `${base}, ${d.base_width}x${d.base_height} -> ${d.head_width}x${d.head_height}`;
    }
    return base;
  }
  if (v.kind === "errored") {
    const msg = v.message.split("\n")[0] ?? "";
    const short = msg.length > 80 ? `${msg.slice(0, 77)}...` : msg;
    return `errored (${v.phase}): ${short}`;
  }
  return v.kind;
}

function rowPriority(kind: SnapshotResult["verdict"]["kind"]): number {
  switch (kind) {
    case "errored":
      return 0;
    case "changed":
      return 1;
    case "new":
      return 2;
    case "removed":
      return 3;
    case "skipped":
      return 4;
    default:
      return 5;
  }
}

export function renderPrMarkdown(build: LoadedBuild, reportUrl?: string): string {
  const detail = buildDetail(build);
  const summary = build.summary ?? computeSummary(build.header, build.shards);
  const c = summary.counts;
  const h = build.header;

  const lines: string[] = [
    STICKY_MARKER,
    `## storydiff: ${build.status}`,
    "",
    `**${headline(build)}**`,
    "",
  ];

  const meta: string[] = [`Build \`${h.id}\``];
  if (h.git.branch) meta.push(`on \`${h.git.branch}\``);
  if (h.git.commit) meta.push(`at \`${h.git.commit.slice(0, 7)}\``);
  let metaLine = meta.join(" ");
  if (h.baseline) metaLine += `, compared with baseline \`${h.baseline}\``;
  if (build.summary) metaLine += `, took ${formatDuration(build.summary.duration_ms)}`;
  lines.push(`${metaLine}.`);

  if (summary.env_mismatch) {
    lines.push("", "> Warning: baseline was captured in a different environment.");
  }

  lines.push(
    "",
    "| Total | Unchanged | Changed | New | Removed | Errored | Skipped |",
    "|---:|---:|---:|---:|---:|---:|---:|",
    `| ${c.total} | ${c.unchanged} | ${c.changed} | ${c.new} | ${c.removed} | ${c.errored} | ${c.skipped} |`,
  );

  const notable = detail.rows
    .filter((r) => r.verdict.kind !== "unchanged" && r.verdict.kind !== "skipped")
    .sort((a, b) => {
      const p = rowPriority(a.verdict.kind) - rowPriority(b.verdict.kind);
      return p !== 0 ? p : a.key < b.key ? -1 : a.key > b.key ? 1 : 0;
    });

  if (notable.length > 0) {
    lines.push("", "| Story | Mode | Verdict | Review | Flags |", "|---|---|---|---|---|");
    for (const row of notable.slice(0, MAX_REPORT_ROWS)) {
      const flags: string[] = [];
      if (row.hot_mismatch) flags.push("hot mismatch");
      if (row.unstable) flags.push("unstable");
      if (row.truncated) flags.push("truncated");
      const review = row.decision === "none" ? "" : row.decision;
      lines.push(
        `| \`${escapeCell(row.story_id)}\` | ${escapeCell(row.mode)} | ${escapeCell(verdictText(row))} | ${review} | ${flags.join(", ")} |`,
      );
    }
    if (notable.length > MAX_REPORT_ROWS) {
      lines.push("", `Showing ${MAX_REPORT_ROWS} of ${notable.length} changed or errored snapshots.`);
    }
  }

  if (reportUrl) {
    lines.push("", `[Open the storydiff report](<${reportUrl}>)`);
  }
  lines.push("");
  return lines.join("\n");
}

interface GithubComment {
  id: number;
  body?: string;
  user?: { login?: string; type?: string };
}

function githubHeaders(token: string): Record<string, string> {
  return {
    Accept: "application/vnd.github+json",
    Authorization: `Bearer ${token}`,
    "X-GitHub-Api-Version": "2022-11-28",
    "User-Agent": "storydiff-review-worker/0.2.0",
    "Content-Type": "application/json",
  };
}

async function resolveViewerLogin(apiBase: string, token: string): Promise<string | null> {
  try {
    const res = await fetch(`${apiBase}/user`, {
      headers: githubHeaders(token),
      redirect: "manual",
    });
    if (!res.ok) return null;
    const data = (await res.json()) as { login?: string };
    return data.login || null;
  } catch {
    return null;
  }
}

async function findStickyComment(
  apiBase: string,
  repo: string,
  pr: number,
  token: string,
): Promise<number | null> {
  const viewer = await resolveViewerLogin(apiBase, token);
  for (let page = 1; ; page++) {
    const url = `${apiBase}/repos/${repo}/issues/${pr}/comments?per_page=${COMMENT_PAGE_SIZE}&page=${page}`;
    const res = await fetch(url, {
      headers: githubHeaders(token),
      redirect: "manual",
    });
    if (!res.ok) {
      throw new Error(`GitHub list comments failed with HTTP ${res.status}`);
    }
    const comments = (await res.json()) as GithubComment[];
    for (const c of comments) {
      if (!c.body?.trimStart().startsWith(STICKY_MARKER)) continue;
      const login = (c.user?.login ?? "").toLowerCase();
      const isActionsBot = login === "github-actions[bot]";
      const isViewer = viewer !== null && login === viewer.toLowerCase();
      if (isViewer || isActionsBot) return c.id;
    }
    if (comments.length < COMMENT_PAGE_SIZE) break;
  }
  return null;
}

export async function syncBuildToGithub(options: {
  build: LoadedBuild;
  token?: string;
  allowedRepo?: string;
  context: string;
  apiBase: string;
  reportUrl: string;
}): Promise<GithubSyncResult> {
  const { build, token, allowedRepo, context, apiBase, reportUrl } = options;
  if (!token) {
    return { synced: false, skipped_reason: "GITHUB_TOKEN not configured" };
  }
  if (!allowedRepo || !isValidRepo(allowedRepo)) {
    return { synced: false, skipped_reason: "GITHUB_REPO allowlist is not configured" };
  }
  const buildRepo = build.header.git.repo;
  if (buildRepo && buildRepo.toLowerCase() !== allowedRepo.toLowerCase()) {
    return {
      synced: false,
      skipped_reason: `build repo ${buildRepo} does not match allowed GITHUB_REPO ${allowedRepo}`,
    };
  }
  const repo = allowedRepo;
  const sha = build.header.git.pr_head_sha || build.header.git.commit || "";
  if (!SHA_RE.test(sha)) {
    return { synced: false, skipped_reason: "build has no valid full commit SHA" };
  }
  let parsedBase: URL;
  try {
    parsedBase = new URL(apiBase);
  } catch {
    return { synced: false, error: "invalid GITHUB_API_URL" };
  }
  if (parsedBase.protocol !== "https:" && parsedBase.protocol !== "http:") {
    return { synced: false, error: "GITHUB_API_URL must use https:// or http://" };
  }

  const base = apiBase.replace(/\/+$/, "");
  const state = commitStatusState(build.status);
  const errors: string[] = [];
  let statusId: number | null = null;
  let commentId: number | null = null;

  try {
    const res = await fetch(`${base}/repos/${repo}/statuses/${sha}`, {
      method: "POST",
      headers: githubHeaders(token),
      redirect: "manual",
      body: JSON.stringify({
        state,
        context,
        description: statusDescription(build),
        target_url: reportUrl,
      }),
    });
    if (!res.ok) {
      const text = await res.text();
      errors.push(`commit status HTTP ${res.status}: ${text.slice(0, 200)}`);
    } else {
      const created = (await res.json()) as { id?: number };
      statusId = created.id ?? null;
    }
  } catch (err) {
    errors.push(`commit status error: ${String(err)}`);
  }

  const pr = build.header.git.pr;
  if (typeof pr === "number" && Number.isInteger(pr) && pr > 0) {
    try {
      const markdown = renderPrMarkdown(build, reportUrl);
      const existingId = await findStickyComment(base, repo, pr, token);
      const payload = JSON.stringify({ body: markdown });
      let res: Response;
      if (existingId) {
        res = await fetch(`${base}/repos/${repo}/issues/comments/${existingId}`, {
          method: "PATCH",
          headers: githubHeaders(token),
          redirect: "manual",
          body: payload,
        });
        if (res.status === 403 || res.status === 404) {
          res = await fetch(`${base}/repos/${repo}/issues/${pr}/comments`, {
            method: "POST",
            headers: githubHeaders(token),
            redirect: "manual",
            body: payload,
          });
        }
      } else {
        res = await fetch(`${base}/repos/${repo}/issues/${pr}/comments`, {
          method: "POST",
          headers: githubHeaders(token),
          redirect: "manual",
          body: payload,
        });
      }
      if (!res.ok) {
        const text = await res.text();
        errors.push(`PR comment HTTP ${res.status}: ${text.slice(0, 200)}`);
      } else {
        const created = (await res.json()) as { id?: number };
        commentId = created.id ?? null;
      }
    } catch (err) {
      errors.push(`PR comment error: ${String(err)}`);
    }
  }

  if (errors.length > 0) {
    return {
      synced: false,
      state,
      status_id: statusId,
      comment_id: commentId,
      error: errors.join("; "),
    };
  }
  return {
    synced: true,
    state,
    status_id: statusId,
    comment_id: commentId,
  };
}
