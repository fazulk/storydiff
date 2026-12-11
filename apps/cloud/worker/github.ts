import { signGitHubAppJwt } from "./crypto.ts";
import { buildDetail, computeSummary, effectiveDecision } from "./fold.ts";
import type {
  BuildStatus,
  CloudEnv,
  GithubSyncResult,
  LoadedBuild,
  ProjectRow,
  SnapshotResult,
} from "./types.ts";

export const STICKY_MARKER = "<!-- storydiff:pr-comment -->";
const MAX_REPORT_ROWS = 50;
const COMMENT_PAGE_SIZE = 100;
const STATUS_DESC_LIMIT = 140;
const GITHUB_BODY_LIMIT = 60_000;
const SHA_RE = /^[0-9a-fA-F]{40}$|^[0-9a-fA-F]{64}$/;
const REPO_SEGMENT_RE = /^[A-Za-z0-9._-]+$/;

export function isValidRepoParts(owner: string, name: string): boolean {
  return (
    REPO_SEGMENT_RE.test(owner) &&
    REPO_SEGMENT_RE.test(name) &&
    owner !== "." &&
    owner !== ".." &&
    name !== "." &&
    name !== ".."
  );
}

export function apiBaseOf(env: CloudEnv): string {
  const raw = env.GITHUB_API_URL || "https://api.github.com";
  const parsed = new URL(raw);
  if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
    throw new Error("GITHUB_API_URL must use https:// or http://");
  }
  return raw.replace(/\/+$/, "");
}

function ghHeaders(token: string): Record<string, string> {
  return {
    Accept: "application/vnd.github+json",
    Authorization: `Bearer ${token}`,
    "X-GitHub-Api-Version": "2022-11-28",
    "User-Agent": "storydiff-cloud/0.3.0",
    "Content-Type": "application/json",
  };
}

export function checkStatusPayload(status: BuildStatus): {
  status: "in_progress" | "completed";
  conclusion?: "success" | "failure";
  simpleState: "pending" | "success" | "failure";
} {
  switch (status) {
    case "passed":
    case "accepted":
      return { status: "completed", conclusion: "success", simpleState: "success" };
    case "pending":
    case "incomplete":
      return { status: "in_progress", simpleState: "pending" };
    case "rejected":
    case "failed":
      return { status: "completed", conclusion: "failure", simpleState: "failure" };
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

export function statusTitle(build: LoadedBuild): string {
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
  return ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(1)} s`;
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

export function renderPrMarkdown(build: LoadedBuild, reportUrl: string): string {
  const detail = buildDetail(build, (id) => `/blobs/${id}`);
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

  lines.push("", `[Review visual diffs in Storydiff](<${reportUrl}>)`, "");
  const out = lines.join("\n");
  return out.length > GITHUB_BODY_LIMIT ? out.slice(0, GITHUB_BODY_LIMIT) : out;
}

const tokenCache = new Map<number, { token: string; expiresAt: number }>();

export async function getInstallationToken(
  env: CloudEnv,
  installationId: number,
): Promise<string> {
  const cached = tokenCache.get(installationId);
  if (cached && cached.expiresAt > Date.now() + 120_000) {
    return cached.token;
  }
  if (!env.GITHUB_APP_ID || !env.GITHUB_APP_PRIVATE_KEY) {
    throw new Error("GITHUB_APP_ID and GITHUB_APP_PRIVATE_KEY are not configured");
  }
  const jwt = await signGitHubAppJwt(env.GITHUB_APP_ID, env.GITHUB_APP_PRIVATE_KEY);
  const base = apiBaseOf(env);
  const res = await fetch(`${base}/app/installations/${installationId}/access_tokens`, {
    method: "POST",
    headers: ghHeaders(jwt),
    redirect: "manual",
  });
  if (!res.ok) {
    const text = await res.text();
    throw new Error(`installation token failed (${res.status}): ${text.slice(0, 200)}`);
  }
  const data = (await res.json()) as { token: string; expires_at?: string };
  const expiresAt = data.expires_at ? Date.parse(data.expires_at) : Date.now() + 50 * 60_000;
  tokenCache.set(installationId, { token: data.token, expiresAt });
  return data.token;
}

export async function findRepoInstallationId(
  env: CloudEnv,
  owner: string,
  name: string,
): Promise<number | null> {
  if (!env.GITHUB_APP_ID || !env.GITHUB_APP_PRIVATE_KEY) return null;
  const jwt = await signGitHubAppJwt(env.GITHUB_APP_ID, env.GITHUB_APP_PRIVATE_KEY);
  const base = apiBaseOf(env);
  const res = await fetch(`${base}/repos/${owner}/${name}/installation`, {
    headers: ghHeaders(jwt),
    redirect: "manual",
  });
  if (res.status === 404) return null;
  if (!res.ok) return null;
  const data = (await res.json()) as { id?: number };
  return typeof data.id === "number" ? data.id : null;
}

export interface RepoAccess {
  exists: boolean;
  repoId: number | null;
  isPrivate: boolean;
  defaultBranch: string;
  canRead: boolean;
  canReview: boolean;
  canManage: boolean;
  isAdmin: boolean;
}

export async function checkUserRepoAccess(
  env: CloudEnv,
  userToken: string,
  owner: string,
  name: string,
): Promise<RepoAccess> {
  const base = apiBaseOf(env);
  const res = await fetch(`${base}/repos/${owner}/${name}`, {
    headers: ghHeaders(userToken),
    redirect: "manual",
  });
  if (res.status === 404 || res.status === 403 || res.status === 401) {
    return {
      exists: false,
      repoId: null,
      isPrivate: true,
      defaultBranch: "main",
      canRead: false,
      canReview: false,
      canManage: false,
      isAdmin: false,
    };
  }
  if (!res.ok) {
    throw new Error(`GitHub repo check failed (${res.status})`);
  }
  const repo = (await res.json()) as {
    id?: number;
    private?: boolean;
    default_branch?: string;
    permissions?: { pull?: boolean; push?: boolean; maintain?: boolean; admin?: boolean };
  };
  const p = repo.permissions ?? {};
  const isAdmin = Boolean(p.admin);
  const canManage = Boolean(p.maintain || p.admin);
  const canReview = Boolean(p.push || canManage);
  const canRead = !repo.private || Boolean(p.pull || canReview);
  return {
    exists: true,
    repoId: typeof repo.id === "number" ? repo.id : null,
    isPrivate: Boolean(repo.private),
    defaultBranch: repo.default_branch || "main",
    canRead,
    canReview,
    canManage,
    isAdmin,
  };
}

/**
 * Live-verifies that a connected project is still genuinely public on GitHub and
 * still matches its immutable `github_repo_id`. Fails closed on any lookup error,
 * privacy change, or repository ID mismatch.
 */
export async function verifyProjectIsPublic(
  env: CloudEnv,
  project: ProjectRow,
): Promise<boolean> {
  if (project.is_private !== 0) return false;
  const base = apiBaseOf(env);
  let headers: Record<string, string> = {
    Accept: "application/vnd.github+json",
    "X-GitHub-Api-Version": "2022-11-28",
    "User-Agent": "storydiff-cloud/0.3.0",
  };
  if (project.installation_id && env.GITHUB_APP_ID && env.GITHUB_APP_PRIVATE_KEY) {
    try {
      const tok = await getInstallationToken(env, project.installation_id);
      headers = ghHeaders(tok);
    } catch {
      // Fall back to unauthenticated public check below.
    }
  }
  try {
    const res = await fetch(`${base}/repos/${project.owner}/${project.name}`, {
      headers,
      redirect: "manual",
    });
    if (!res.ok) {
      return false;
    }
    const repo = (await res.json()) as { id?: number; private?: boolean };
    if (typeof repo.id !== "number" || repo.id !== project.github_repo_id) {
      return false;
    }
    const nowSec = Math.floor(Date.now() / 1000);
    if (repo.private) {
      await env.DB.prepare(
        "UPDATE projects SET is_private = 1, visibility_checked_at = ? WHERE id = ?",
      )
        .bind(nowSec, project.id)
        .run();
      return false;
    }
    await env.DB.prepare("UPDATE projects SET visibility_checked_at = ? WHERE id = ?")
      .bind(nowSec, project.id)
      .run();
    return true;
  } catch {
    return false;
  }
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
}

export async function listConnectableRepos(
  env: CloudEnv,
  userToken: string,
): Promise<ConnectableRepo[]> {
  const base = apiBaseOf(env);
  const byFullName = new Map<string, ConnectableRepo>();

  // 1. Repositories accessible via GitHub App installations belonging to this user.
  try {
    const instRes = await fetch(`${base}/user/installations?per_page=100`, {
      headers: ghHeaders(userToken),
      redirect: "manual",
    });
    if (instRes.ok) {
      const instData = (await instRes.json()) as {
        installations?: Array<{ id: number }>;
      };
      for (const inst of instData.installations ?? []) {
        const repoRes = await fetch(
          `${base}/user/installations/${inst.id}/repositories?per_page=100`,
          { headers: ghHeaders(userToken), redirect: "manual" },
        );
        if (!repoRes.ok) continue;
        const repoData = (await repoRes.json()) as {
          repositories?: Array<{
            full_name: string;
            name: string;
            owner: { login: string };
            private: boolean;
            default_branch?: string;
            permissions?: { push?: boolean; maintain?: boolean; admin?: boolean };
          }>;
        };
        for (const r of repoData.repositories ?? []) {
          byFullName.set(r.full_name.toLowerCase(), {
            full_name: r.full_name,
            owner: r.owner.login,
            name: r.name,
            private: Boolean(r.private),
            default_branch: r.default_branch || "main",
            installation_id: inst.id,
            installed: true,
            can_admin: Boolean(r.permissions?.admin || r.permissions?.maintain || r.permissions?.push),
          });
        }
      }
    }
  } catch {
    // Non-fatal; fallback to user repo listing below.
  }

  // 2. Also include repos the user can push to so they see which repos still need App install.
  try {
    const reposRes = await fetch(
      `${base}/user/repos?affiliation=owner,collaborator,organization_member&sort=updated&per_page=50`,
      { headers: ghHeaders(userToken), redirect: "manual" },
    );
    if (reposRes.ok) {
      const repos = (await reposRes.json()) as Array<{
        full_name: string;
        name: string;
        owner: { login: string };
        private: boolean;
        default_branch?: string;
        permissions?: { push?: boolean; maintain?: boolean; admin?: boolean };
      }>;
      for (const r of repos) {
        if (!r.permissions?.push && !r.permissions?.maintain && !r.permissions?.admin) continue;
        const key = r.full_name.toLowerCase();
        if (!byFullName.has(key)) {
          byFullName.set(key, {
            full_name: r.full_name,
            owner: r.owner.login,
            name: r.name,
            private: Boolean(r.private),
            default_branch: r.default_branch || "main",
            installation_id: null,
            installed: false,
            can_admin: Boolean(r.permissions?.admin || r.permissions?.maintain || r.permissions?.push),
          });
        }
      }
    }
  } catch {
    // Ignore secondary listing error.
  }

  return [...byFullName.values()].sort((a, b) => {
    if (a.installed !== b.installed) return a.installed ? -1 : 1;
    return a.full_name.localeCompare(b.full_name);
  });
}

interface GithubComment {
  id: number;
  body?: string;
  user?: { login?: string; type?: string };
}

async function findOwnedStickyComment(
  apiBase: string,
  fullName: string,
  pr: number,
  token: string,
  mode: "check_run" | "commit_status",
  appSlug?: string,
): Promise<number | null> {
  const expectedBot = appSlug ? `${appSlug.toLowerCase()}[bot]` : null;
  let viewerLogin: string | null = null;
  if (mode === "commit_status") {
    try {
      const me = await fetch(`${apiBase}/user`, { headers: ghHeaders(token), redirect: "manual" });
      if (me.ok) {
        const d = (await me.json()) as { login?: string };
        viewerLogin = d.login?.toLowerCase() ?? null;
      }
    } catch {
      // Fall through to null.
    }
  }

  for (let page = 1; ; page++) {
    const res = await fetch(
      `${apiBase}/repos/${fullName}/issues/${pr}/comments?per_page=${COMMENT_PAGE_SIZE}&page=${page}`,
      { headers: ghHeaders(token), redirect: "manual" },
    );
    if (!res.ok) throw new Error(`list comments failed (${res.status})`);
    const comments = (await res.json()) as GithubComment[];
    for (const c of comments) {
      if (!c.body?.trimStart().startsWith(STICKY_MARKER)) continue;
      const login = (c.user?.login ?? "").toLowerCase();
      if (mode === "check_run" && expectedBot && login === expectedBot) {
        return c.id;
      }
      if (mode === "commit_status" && viewerLogin && login === viewerLogin) {
        return c.id;
      }
    }
    if (comments.length < COMMENT_PAGE_SIZE) break;
  }
  return null;
}

export async function syncProjectBuildToGithub(options: {
  env: CloudEnv;
  project: ProjectRow;
  build: LoadedBuild;
  existingCheckRunId?: number | null;
  existingCommentId?: number | null;
  reportUrl: string;
}): Promise<GithubSyncResult> {
  const { env, project, build, existingCheckRunId, existingCommentId, reportUrl } = options;

  const persistSyncState = async (
    syncStatus: "synced" | "failed" | "skipped",
    syncError: string | null,
    checkRunId: number | null = null,
    commentId: number | null = null,
  ) => {
    await env.DB.prepare(
      `UPDATE builds
       SET check_run_id = COALESCE(?, check_run_id),
           comment_id = COALESCE(?, comment_id),
           github_sync_status = ?,
           github_sync_error = ?,
           updated_at = ?
       WHERE project_id = ? AND build_id = ?`,
    )
      .bind(
        checkRunId,
        commentId,
        syncStatus,
        syncError,
        new Date().toISOString(),
        project.id,
        build.header.id,
      )
      .run();
  };

  const sha = build.header.git.pr_head_sha || build.header.git.commit || "";
  if (!SHA_RE.test(sha)) {
    const reason = "build has no full Git commit SHA";
    await persistSyncState("skipped", reason);
    return { synced: false, skipped_reason: reason };
  }

  // Never let an older build overwrite a newer finalized build's check status for the same commit SHA.
  const newerShaBuild = await env.DB.prepare(
    `SELECT build_id FROM builds
     WHERE project_id = ? AND complete = 1 AND COALESCE(pr_head_sha, commit_sha) = ? AND build_id > ?
     ORDER BY build_id DESC LIMIT 1`,
  )
    .bind(project.id, sha, build.header.id)
    .first<{ build_id: string }>();
  if (newerShaBuild) {
    const reason = `superseded by newer finalized build ${newerShaBuild.build_id} for commit ${sha.slice(0, 7)}`;
    await persistSyncState("skipped", reason);
    return { synced: false, skipped_reason: reason };
  }

  const base = apiBaseOf(env);
  const context = project.check_context || env.GITHUB_CHECK_CONTEXT || "storydiff";
  const check = checkStatusPayload(build.status);
  const markdown = renderPrMarkdown(build, reportUrl);
  const title = statusTitle(build);
  const errors: string[] = [];

  // Prefer GitHub App installation token (native yellow in_progress Check Runs owned by the App).
  let token: string | null = null;
  let mode: "check_run" | "commit_status" = "commit_status";
  let installationId = project.installation_id;

  if (env.GITHUB_APP_ID && env.GITHUB_APP_PRIVATE_KEY) {
    if (!installationId) {
      installationId = await findRepoInstallationId(env, project.owner, project.name);
      if (installationId) {
        await env.DB.prepare("UPDATE projects SET installation_id = ? WHERE id = ?")
          .bind(installationId, project.id)
          .run();
      }
    }
    if (installationId) {
      try {
        token = await getInstallationToken(env, installationId);
        mode = "check_run";
      } catch (err) {
        errors.push(String(err));
      }
    }
  }

  if (!token && env.GITHUB_TOKEN) {
    token = env.GITHUB_TOKEN;
    mode = "commit_status";
  }

  if (!token) {
    const reason =
      errors[0] || "GitHub App is not installed on this repository (install it from Connect)";
    await persistSyncState(errors.length > 0 ? "failed" : "skipped", reason);
    return {
      synced: false,
      skipped_reason: errors.length > 0 ? undefined : reason,
      error: errors.length > 0 ? reason : undefined,
    };
  }

  // Verify the target repository still matches the immutable GitHub repository ID before publishing.
  try {
    const repoRes = await fetch(`${base}/repos/${project.full_name}`, {
      headers: ghHeaders(token),
      redirect: "manual",
    });
    if (!repoRes.ok) {
      const msg = `repository identity check failed (HTTP ${repoRes.status})`;
      await persistSyncState("failed", msg);
      return { synced: false, mode, state: check.simpleState, error: msg };
    }
    const repoMeta = (await repoRes.json()) as { id?: number; private?: boolean };
    if (typeof repoMeta.id !== "number" || repoMeta.id !== project.github_repo_id) {
      const msg = `refusing GitHub sync: ${project.full_name} repository ID no longer matches connected project`;
      await persistSyncState("failed", msg);
      return { synced: false, mode, state: check.simpleState, error: msg };
    }
    if (typeof repoMeta.private === "boolean" && (repoMeta.private ? 1 : 0) !== project.is_private) {
      await env.DB.prepare(
        "UPDATE projects SET is_private = ?, visibility_checked_at = ? WHERE id = ?",
      )
        .bind(repoMeta.private ? 1 : 0, Math.floor(Date.now() / 1000), project.id)
        .run();
    }
  } catch (err) {
    const msg = `repository identity check error: ${String(err)}`;
    await persistSyncState("failed", msg);
    return { synced: false, mode, state: check.simpleState, error: msg };
  }

  let checkRunId: number | null = existingCheckRunId ?? null;
  let statusId: number | null = null;
  let commentId: number | null = existingCommentId ?? null;

  if (mode === "check_run") {
    const payload: Record<string, unknown> = {
      name: context,
      head_sha: sha,
      status: check.status,
      details_url: reportUrl,
      external_id: build.header.id,
      output: {
        title,
        summary: markdown,
      },
    };
    if (check.conclusion) {
      payload.conclusion = check.conclusion;
      payload.completed_at = new Date().toISOString();
    }
    try {
      let res: Response;
      if (checkRunId) {
        res = await fetch(`${base}/repos/${project.full_name}/check-runs/${checkRunId}`, {
          method: "PATCH",
          headers: ghHeaders(token),
          redirect: "manual",
          body: JSON.stringify(payload),
        });
        if (res.status === 404 || res.status === 422) {
          res = await fetch(`${base}/repos/${project.full_name}/check-runs`, {
            method: "POST",
            headers: ghHeaders(token),
            redirect: "manual",
            body: JSON.stringify(payload),
          });
        }
      } else {
        res = await fetch(`${base}/repos/${project.full_name}/check-runs`, {
          method: "POST",
          headers: ghHeaders(token),
          redirect: "manual",
          body: JSON.stringify(payload),
        });
      }
      if (!res.ok) {
        errors.push(`check run HTTP ${res.status}: ${(await res.text()).slice(0, 200)}`);
      } else {
        const created = (await res.json()) as { id?: number; status?: string };
        // If GitHub refused to reopen a completed check run back to in_progress, create a fresh one.
        if (
          checkRunId &&
          check.status === "in_progress" &&
          created.status &&
          created.status !== "in_progress"
        ) {
          const freshRes = await fetch(`${base}/repos/${project.full_name}/check-runs`, {
            method: "POST",
            headers: ghHeaders(token),
            redirect: "manual",
            body: JSON.stringify(payload),
          });
          if (!freshRes.ok) {
            errors.push(`check run reopen HTTP ${freshRes.status}: ${(await freshRes.text()).slice(0, 200)}`);
          } else {
            const fresh = (await freshRes.json()) as { id?: number };
            if (typeof fresh.id === "number") checkRunId = fresh.id;
          }
        } else if (typeof created.id === "number") {
          checkRunId = created.id;
        }
      }
    } catch (err) {
      errors.push(`check run error: ${String(err)}`);
    }
  } else {
    try {
      const res = await fetch(`${base}/repos/${project.full_name}/statuses/${sha}`, {
        method: "POST",
        headers: ghHeaders(token),
        redirect: "manual",
        body: JSON.stringify({
          state: check.simpleState,
          context,
          description: title,
          target_url: reportUrl,
        }),
      });
      if (!res.ok) {
        errors.push(`commit status HTTP ${res.status}: ${(await res.text()).slice(0, 200)}`);
      } else {
        const created = (await res.json()) as { id?: number };
        if (typeof created.id === "number") statusId = created.id;
      }
    } catch (err) {
      errors.push(`commit status error: ${String(err)}`);
    }
  }

  const pr = build.header.git.pr;
  if (typeof pr === "number" && Number.isInteger(pr) && pr > 0) {
    // Only update the shared sticky PR comment when this is the newest finalized build for the PR.
    const newerPrBuild = await env.DB.prepare(
      `SELECT build_id FROM builds
       WHERE project_id = ? AND complete = 1 AND pr_number = ? AND build_id > ?
       ORDER BY build_id DESC LIMIT 1`,
    )
      .bind(project.id, pr, build.header.id)
      .first<{ build_id: string }>();

    if (!newerPrBuild) {
      try {
        const targetId =
          commentId ??
          (await findOwnedStickyComment(base, project.full_name, pr, token, mode, env.GITHUB_APP_SLUG));
        const payload = JSON.stringify({ body: markdown });
        let res: Response;
        if (targetId) {
          res = await fetch(`${base}/repos/${project.full_name}/issues/comments/${targetId}`, {
            method: "PATCH",
            headers: ghHeaders(token),
            redirect: "manual",
            body: payload,
          });
          if (res.status === 403 || res.status === 404) {
            res = await fetch(`${base}/repos/${project.full_name}/issues/${pr}/comments`, {
              method: "POST",
              headers: ghHeaders(token),
              redirect: "manual",
              body: payload,
            });
          }
        } else {
          res = await fetch(`${base}/repos/${project.full_name}/issues/${pr}/comments`, {
            method: "POST",
            headers: ghHeaders(token),
            redirect: "manual",
            body: payload,
          });
        }
        if (!res.ok) {
          errors.push(`PR comment HTTP ${res.status}: ${(await res.text()).slice(0, 200)}`);
        } else {
          const created = (await res.json()) as { id?: number };
          if (typeof created.id === "number") commentId = created.id;
        }
      } catch (err) {
        errors.push(`PR comment error: ${String(err)}`);
      }
    }
  }

  if (errors.length > 0) {
    const errText = errors.join("; ");
    await persistSyncState("failed", errText, checkRunId, commentId);
    return {
      synced: false,
      mode,
      state: check.simpleState,
      check_run_id: checkRunId,
      status_id: statusId,
      comment_id: commentId,
      error: errText,
    };
  }
  await persistSyncState("synced", null, checkRunId, commentId);
  return {
    synced: true,
    mode,
    state: check.simpleState,
    check_run_id: checkRunId,
    status_id: statusId,
    comment_id: commentId,
  };
}
