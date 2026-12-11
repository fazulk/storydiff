import {
  getSessionUser,
  handleGithubOAuthCallback,
  isOAuthConfigured,
  logoutSession,
  startGithubOAuth,
} from "./auth.ts";
import { randomToken, sha256Hex, verifyGitHubWebhookSignature } from "./crypto.ts";
import { buildDetail, computeSummary, parseSnapshotKey } from "./fold.ts";
import {
  checkUserRepoAccess,
  findRepoInstallationId,
  isValidRepoParts,
  listConnectableRepos,
  syncProjectBuildToGithub,
} from "./github.ts";
import { HttpError, ProjectR2Store } from "./r2.ts";
import type {
  BuildIndexRow,
  CloudEnv,
  Decision,
  LoadedBuild,
  ProjectRow,
  SessionUser,
} from "./types.ts";
import { isValidUlid, newUlid } from "./ulid.ts";

const CLOUD_VERSION = "0.3.0";
const CSRF_HEADER = "x-storydiff-request";
const MAX_JSON_BODY = 64 * 1024;
const MAX_OBJECT_UPLOAD = 25 * 1024 * 1024;
const MAX_COMMENT_LEN = 10_000;
const CONTENT_SECURITY_POLICY =
  "default-src 'self'; img-src 'self' data: blob: https://avatars.githubusercontent.com; " +
  "style-src 'self' 'unsafe-inline'; script-src 'self'; frame-ancestors 'none'; " +
  "base-uri 'none'; form-action 'self'";

function withSecurityHeaders(response: Response): Response {
  const headers = new Headers(response.headers);
  headers.set("X-Content-Type-Options", "nosniff");
  headers.set("X-Frame-Options", "DENY");
  headers.set("Referrer-Policy", "no-referrer");
  headers.set("Content-Security-Policy", CONTENT_SECURITY_POLICY);
  return new Response(response.body, {
    status: response.status,
    statusText: response.statusText,
    headers,
  });
}

function json(status: number, body: unknown): Response {
  return withSecurityHeaders(
    new Response(JSON.stringify(body), {
      status,
      headers: {
        "Content-Type": "application/json; charset=utf-8",
        "Cache-Control": "no-store",
      },
    }),
  );
}

function publicOriginOf(request: Request, env: CloudEnv): string {
  if (env.PUBLIC_URL) {
    try {
      const u = new URL(env.PUBLIC_URL);
      if (u.protocol === "https:" || u.protocol === "http:") return u.origin;
    } catch {
      // Fallback to request origin.
    }
  }
  return new URL(request.url).origin;
}

function requireCsrfAndSameOrigin(request: Request): void {
  if (request.headers.get(CSRF_HEADER) !== "1") {
    throw new HttpError(403, "missing X-Storydiff-Request: 1 header");
  }
  const origin = request.headers.get("origin");
  if (origin !== null) {
    if (origin !== new URL(request.url).origin) {
      throw new HttpError(403, "cross-origin mutation requests are refused");
    }
  }
}

async function readBoundedBytes(request: Request, limit: number): Promise<Uint8Array> {
  const declared = Number.parseInt(request.headers.get("content-length") ?? "", 10);
  if (Number.isFinite(declared) && declared > limit) {
    throw new HttpError(413, "request body exceeds maximum size");
  }
  const body = request.body;
  if (!body) return new Uint8Array(0);
  const reader = body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.byteLength;
      if (total > limit) {
        await reader.cancel();
        throw new HttpError(413, "request body exceeds maximum size");
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

async function readJsonObject(request: Request): Promise<Record<string, unknown>> {
  const ct = (request.headers.get("content-type") ?? "").split(";")[0]?.trim().toLowerCase();
  if (ct !== "application/json") {
    throw new HttpError(415, "expected Content-Type: application/json");
  }
  const raw = await readBoundedBytes(request, MAX_JSON_BODY);
  let parsed: unknown;
  try {
    parsed = JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(raw));
  } catch (err) {
    throw new HttpError(400, `invalid JSON body: ${String(err)}`);
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new HttpError(400, "expected a JSON object");
  }
  return parsed as Record<string, unknown>;
}

function decodeSegment(raw: string): string {
  try {
    return decodeURIComponent(raw);
  } catch {
    throw new HttpError(400, "invalid URL percent-encoding");
  }
}

function assertWellFormed(field: string, value: string): void {
  if (!value.isWellFormed()) {
    throw new HttpError(400, `${field} contains invalid UTF-16 surrogate code units`);
  }
}

async function authenticateProjectToken(request: Request, env: CloudEnv): Promise<ProjectRow> {
  const auth = request.headers.get("authorization") ?? "";
  const token = auth.startsWith("Bearer ") ? auth.slice("Bearer ".length).trim() : "";
  if (!token) throw new HttpError(401, "Authorization: Bearer <project-token> is required");
  const hash = await sha256Hex(token);
  const project = await env.DB.prepare("SELECT * FROM projects WHERE token_hash = ?")
    .bind(hash)
    .first<ProjectRow>();
  if (!project) throw new HttpError(401, "invalid project token");
  return project;
}

async function findProjectBySlug(
  env: CloudEnv,
  owner: string,
  name: string,
): Promise<ProjectRow> {
  if (!isValidRepoParts(owner, name)) {
    throw new HttpError(400, "invalid repository name");
  }
  const fullName = `${owner}/${name}`.toLowerCase();
  const project = await env.DB.prepare("SELECT * FROM projects WHERE LOWER(full_name) = ?")
    .bind(fullName)
    .first<ProjectRow>();
  if (!project) throw new HttpError(404, `project ${owner}/${name} not found`);
  return project;
}

async function indexBuildInD1(
  env: CloudEnv,
  project: ProjectRow,
  build: LoadedBuild,
): Promise<void> {
  const summary = build.summary ?? computeSummary(build.header, build.shards);
  const now = new Date().toISOString();
  await env.DB.prepare(
    `INSERT INTO builds (
       project_id, build_id, created_at, branch, commit_sha, pr_number, pr_head_sha,
       baseline_id, status, counts_json, duration_ms, review_count, complete, updated_at
     ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
     ON CONFLICT(project_id, build_id) DO UPDATE SET
       branch = excluded.branch,
       commit_sha = excluded.commit_sha,
       pr_number = excluded.pr_number,
       pr_head_sha = excluded.pr_head_sha,
       baseline_id = excluded.baseline_id,
       status = excluded.status,
       counts_json = excluded.counts_json,
       duration_ms = excluded.duration_ms,
       review_count = excluded.review_count,
       complete = excluded.complete,
       updated_at = excluded.updated_at`,
  )
    .bind(
      project.id,
      build.header.id,
      build.header.created_at,
      build.header.git.branch,
      build.header.git.commit,
      build.header.git.pr,
      build.header.git.pr_head_sha ?? null,
      build.header.baseline,
      build.status,
      JSON.stringify(summary.counts),
      build.summary?.duration_ms ?? null,
      build.reviews.length,
      build.summary ? 1 : 0,
      now,
    )
    .run();
}

async function ensureProjectAccess(
  env: CloudEnv,
  project: ProjectRow,
  user: SessionUser | null,
  level: "read" | "review" | "admin",
): Promise<{ canReview: boolean; isAdmin: boolean }> {
  if (!user) {
    if (level === "read" && project.is_private === 0) {
      return { canReview: false, isAdmin: false };
    }
    throw new HttpError(401, "sign in with GitHub to access this repository");
  }
  const access = await checkUserRepoAccess(env, user.gh_token, project.owner, project.name);
  if (level === "read" && !access.canRead) {
    throw new HttpError(403, `you do not have read access to ${project.full_name}`);
  }
  if (level === "review" && !access.canReview) {
    throw new HttpError(403, `write access on ${project.full_name} is required to review diffs`);
  }
  if (level === "admin" && !access.isAdmin && !access.canReview) {
    throw new HttpError(403, `admin or maintainer access on ${project.full_name} is required`);
  }
  return { canReview: access.canReview, isAdmin: access.isAdmin };
}

function formatBuildRow(row: BuildIndexRow) {
  let counts = {};
  try {
    counts = JSON.parse(row.counts_json);
  } catch {
    counts = {};
  }
  return {
    id: row.build_id,
    created_at: row.created_at,
    branch: row.branch,
    commit_sha: row.commit_sha,
    pr_number: row.pr_number,
    pr_head_sha: row.pr_head_sha,
    baseline_id: row.baseline_id,
    status: row.status,
    counts,
    duration_ms: row.duration_ms,
    review_count: row.review_count,
    complete: row.complete === 1,
    check_run_id: row.check_run_id,
    comment_id: row.comment_id,
  };
}

function buildUrlFor(origin: string, project: ProjectRow, buildId: string): string {
  return `${origin}/projects/${encodeURIComponent(project.owner)}/${encodeURIComponent(project.name)}/builds/${encodeURIComponent(buildId)}`;
}

async function handleStoreIngest(
  request: Request,
  env: CloudEnv,
  path: string,
  method: string,
): Promise<Response> {
  const project = await authenticateProjectToken(request, env);
  const store = new ProjectR2Store(env.BUCKET, project.storage_prefix);
  const url = new URL(request.url);

  if (path === "/api/store/list" && method === "GET") {
    const prefix = url.searchParams.get("prefix") ?? "";
    const cursor = url.searchParams.get("cursor") ?? undefined;
    const page = await store.listObjectsPage(prefix, cursor);
    return json(200, page);
  }

  if (path.startsWith("/api/store/objects/")) {
    const relKey = decodeSegment(path.slice("/api/store/objects/".length));
    if (method === "GET") {
      const obj = await store.getObject(relKey);
      if (!obj) return new Response("not found", { status: 404 });
      return withSecurityHeaders(
        new Response(obj.body, {
          status: 200,
          headers: {
            "Content-Type": obj.httpMetadata?.contentType || "application/octet-stream",
            "Cache-Control": "no-store",
          },
        }),
      );
    }
    if (method === "HEAD") {
      const obj = await store.headObject(relKey);
      return withSecurityHeaders(new Response(null, { status: obj ? 200 : 404 }));
    }
    if (method === "PUT") {
      if (request.headers.get("if-none-match") !== "*") {
        throw new HttpError(400, "If-None-Match: * header is required");
      }
      const bytes = await readBoundedBytes(request, MAX_OBJECT_UPLOAD);
      const contentType = relKey.endsWith(".png")
        ? "image/png"
        : relKey.endsWith(".json")
          ? "application/json"
          : "application/octet-stream";
      const outcome = await store.putObjectNew(relKey, bytes, contentType);
      if (outcome === "exists") {
        return withSecurityHeaders(new Response("precondition failed", { status: 412 }));
      }

      // Automatically index builds into D1 and trigger GitHub App Check Run on finalization.
      const buildMatch = /^builds\/([^/]+)\/(header|summary)\.json$/.exec(relKey);
      if (buildMatch && isValidUlid(buildMatch[1]!)) {
        const buildId = buildMatch[1]!;
        const kind = buildMatch[2]!;
        const origin = publicOriginOf(request, env);
        try {
          const loaded = await store.loadBuild(buildId);
          if (loaded) {
            await indexBuildInD1(env, project, loaded);
            if (kind === "summary") {
              const existing = await env.DB.prepare(
                "SELECT check_run_id, comment_id FROM builds WHERE project_id = ? AND build_id = ?",
              )
                .bind(project.id, buildId)
                .first<{ check_run_id: number | null; comment_id: number | null }>();
              await syncProjectBuildToGithub({
                env,
                project,
                build: loaded,
                existingCheckRunId: existing?.check_run_id,
                existingCommentId: existing?.comment_id,
                reportUrl: buildUrlFor(origin, project, buildId),
              });
            }
          }
        } catch {
          // Non-fatal: the object itself is safely stored in R2; users can also trigger /sync.
        }
      }

      return withSecurityHeaders(new Response(null, { status: 201 }));
    }
  }

  return json(404, { error: "unknown store endpoint" });
}

async function handleGithubWebhook(request: Request, env: CloudEnv): Promise<Response> {
  if (!env.GITHUB_WEBHOOK_SECRET) {
    throw new HttpError(503, "GITHUB_WEBHOOK_SECRET is not configured");
  }
  const raw = await readBoundedBytes(request, 256 * 1024);
  const sig = request.headers.get("x-hub-signature-256");
  if (!(await verifyGitHubWebhookSignature(env.GITHUB_WEBHOOK_SECRET, raw, sig))) {
    throw new HttpError(401, "invalid webhook signature");
  }
  const event = request.headers.get("x-github-event") ?? "";
  let payload: Record<string, unknown>;
  try {
    payload = JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(raw));
  } catch {
    throw new HttpError(400, "invalid webhook JSON");
  }
  const now = new Date().toISOString();
  const installation = payload.installation as
    | { id?: number; account?: { login?: string; type?: string; avatar_url?: string } }
    | undefined;
  const instId = installation?.id;

  if (event === "installation" && typeof instId === "number") {
    const action = String(payload.action ?? "");
    if (action === "deleted") {
      await env.DB.prepare("DELETE FROM installations WHERE installation_id = ?")
        .bind(instId)
        .run();
      await env.DB.prepare("UPDATE projects SET installation_id = NULL WHERE installation_id = ?")
        .bind(instId)
        .run();
    } else {
      await env.DB.prepare(
        `INSERT INTO installations (installation_id, account_login, account_type, avatar_url, suspended_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT(installation_id) DO UPDATE SET
           account_login = excluded.account_login,
           account_type = excluded.account_type,
           avatar_url = excluded.avatar_url,
           suspended_at = excluded.suspended_at,
           updated_at = excluded.updated_at`,
      )
        .bind(
          instId,
          installation?.account?.login ?? "unknown",
          installation?.account?.type ?? "User",
          installation?.account?.avatar_url ?? null,
          action === "suspend" ? now : null,
          now,
        )
        .run();
    }
  } else if (event === "installation_repositories" && typeof instId === "number") {
    const added = (payload.repositories_added as Array<{ full_name?: string }>) ?? [];
    const removed = (payload.repositories_removed as Array<{ full_name?: string }>) ?? [];
    for (const r of added) {
      if (!r.full_name) continue;
      await env.DB.prepare(
        "UPDATE projects SET installation_id = ? WHERE LOWER(full_name) = ?",
      )
        .bind(instId, r.full_name.toLowerCase())
        .run();
    }
    for (const r of removed) {
      if (!r.full_name) continue;
      await env.DB.prepare(
        "UPDATE projects SET installation_id = NULL WHERE LOWER(full_name) = ? AND installation_id = ?",
      )
        .bind(r.full_name.toLowerCase(), instId)
        .run();
    }
  }

  return json(200, { ok: true, event });
}

export async function handleRequest(
  request: Request,
  env: CloudEnv,
): Promise<Response> {
  const url = new URL(request.url);
  const path = url.pathname;
  const method = request.method.toUpperCase();

  try {
    // OAuth & Auth routes
    if (path === "/auth/github" && method === "GET") {
      return await startGithubOAuth(request, env);
    }
    if (path === "/auth/github/callback" && method === "GET") {
      return await handleGithubOAuthCallback(request, env);
    }
    if (path === "/auth/logout" && method === "POST") {
      requireCsrfAndSameOrigin(request);
      return await logoutSession(request, env);
    }

    // GitHub App Webhook
    if (path === "/api/webhooks/github" && method === "POST") {
      return await handleGithubWebhook(request, env);
    }

    // Tenant-isolated HTTP ObjectStore API (authenticated by project token)
    if (path.startsWith("/api/store/")) {
      return await handleStoreIngest(request, env, path, method);
    }

    // Health & capabilities
    if (path === "/api/health" && method === "GET") {
      return json(200, {
        ok: true,
        version: CLOUD_VERSION,
        oauth_enabled: isOAuthConfigured(env),
        github_app_configured: Boolean(env.GITHUB_APP_ID && env.GITHUB_APP_PRIVATE_KEY),
        github_app_slug: env.GITHUB_APP_SLUG || "storydiff-cloud",
      });
    }

    const user = await getSessionUser(request, env);

    if (path === "/api/me" && method === "GET") {
      return json(200, {
        user: user
          ? {
              github_id: user.github_id,
              login: user.login,
              name: user.name,
              avatar_url: user.avatar_url,
            }
          : null,
        oauth_enabled: isOAuthConfigured(env),
        github_app_slug: env.GITHUB_APP_SLUG || "storydiff-cloud",
        github_app_install_url: env.GITHUB_APP_SLUG
          ? `https://github.com/apps/${encodeURIComponent(env.GITHUB_APP_SLUG)}/installations/new`
          : null,
      });
    }

    // Legacy #build=<id> resolver so v0.2.0 links redirect cleanly to the multi-repo route.
    const resolveMatch = /^\/api\/builds\/([^/]+)\/resolve$/.exec(path);
    if (resolveMatch && method === "GET") {
      const buildId = decodeSegment(resolveMatch[1]!);
      if (!isValidUlid(buildId)) throw new HttpError(400, "invalid build id");
      const found = await env.DB.prepare(
        `SELECT p.owner, p.name, p.is_private, p.id, p.full_name, p.default_branch,
                p.installation_id, p.storage_prefix, p.token_hash, p.token_prefix,
                p.check_context, p.created_by, p.created_at
         FROM builds b JOIN projects p ON p.id = b.project_id
         WHERE b.build_id = ? LIMIT 1`,
      )
        .bind(buildId)
        .first<ProjectRow>();
      if (!found) return json(404, { error: "build not found" });
      await ensureProjectAccess(env, found, user, "read");
      return json(200, { owner: found.owner, name: found.name, build_id: buildId });
    }

    // List connected projects with latest build summary
    if (path === "/api/projects" && method === "GET") {
      const { results } = await env.DB.prepare(
        `SELECT p.*,
                b.build_id AS latest_build_id,
                b.status AS latest_status,
                b.branch AS latest_branch,
                b.pr_number AS latest_pr,
                b.counts_json AS latest_counts_json,
                b.created_at AS latest_created_at
         FROM projects p
         LEFT JOIN builds b ON b.project_id = p.id
           AND b.build_id = (SELECT MAX(b2.build_id) FROM builds b2 WHERE b2.project_id = p.id)
         ORDER BY COALESCE(b.build_id, p.id) DESC
         LIMIT 100`,
      ).all<
        ProjectRow & {
          latest_build_id: string | null;
          latest_status: string | null;
          latest_branch: string | null;
          latest_pr: number | null;
          latest_counts_json: string | null;
          latest_created_at: string | null;
        }
      >();

      const visible = [];
      for (const p of results) {
        if (p.is_private === 1) {
          if (!user) continue;
          const access = await checkUserRepoAccess(env, user.gh_token, p.owner, p.name);
          if (!access.canRead) continue;
        }
        visible.push({
          id: p.id,
          owner: p.owner,
          name: p.name,
          full_name: p.full_name,
          is_private: p.is_private === 1,
          default_branch: p.default_branch,
          installation_id: p.installation_id,
          token_prefix: p.token_prefix,
          check_context: p.check_context,
          created_at: p.created_at,
          latest_build: p.latest_build_id
            ? {
                id: p.latest_build_id,
                status: p.latest_status,
                branch: p.latest_branch,
                pr_number: p.latest_pr,
                counts: p.latest_counts_json ? JSON.parse(p.latest_counts_json) : null,
                created_at: p.latest_created_at,
              }
            : null,
        });
      }
      return json(200, { projects: visible });
    }

    // List GitHub repositories available to connect for the signed-in user
    if (path === "/api/github/available-repos" && method === "GET") {
      if (!user) throw new HttpError(401, "sign in with GitHub to connect repositories");
      const repos = await listConnectableRepos(env, user.gh_token);
      const existing = await env.DB.prepare("SELECT LOWER(full_name) AS fn FROM projects").all<{
        fn: string;
      }>();
      const connected = new Set(existing.results.map((r) => r.fn));
      return json(200, {
        repos: repos.map((r) => ({ ...r, connected: connected.has(r.full_name.toLowerCase()) })),
        install_url: env.GITHUB_APP_SLUG
          ? `https://github.com/apps/${encodeURIComponent(env.GITHUB_APP_SLUG)}/installations/new`
          : null,
      });
    }

    // Connect a repository as a new multi-tenant Storydiff project
    if (path === "/api/projects" && method === "POST") {
      requireCsrfAndSameOrigin(request);
      if (!user) throw new HttpError(401, "sign in with GitHub to connect a repository");
      const body = await readJsonObject(request);
      const owner = String(body.owner ?? "").trim();
      const name = String(body.name ?? "").trim();
      if (!isValidRepoParts(owner, name)) {
        throw new HttpError(400, "provide valid owner and name");
      }
      const access = await checkUserRepoAccess(env, user.gh_token, owner, name);
      if (!access.exists || !access.canReview) {
        throw new HttpError(403, `write or admin permission on ${owner}/${name} is required`);
      }

      const fullName = `${owner}/${name}`;
      const existing = await env.DB.prepare("SELECT id FROM projects WHERE LOWER(full_name) = ?")
        .bind(fullName.toLowerCase())
        .first<{ id: string }>();
      if (existing) {
        throw new HttpError(409, `project ${fullName} is already connected`);
      }

      const installationId = await findRepoInstallationId(env, owner, name);
      const projectId = newUlid();
      const rawToken = randomToken("sd_proj_", 24);
      const tokenHash = await sha256Hex(rawToken);
      const tokenPrefix = rawToken.slice(0, 14);
      const storagePrefix = `projects/${projectId}`;
      const now = new Date().toISOString();

      await env.DB.prepare(
        `INSERT INTO projects (
           id, owner, name, full_name, is_private, default_branch, installation_id,
           storage_prefix, token_hash, token_prefix, check_context, created_by, created_at
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
        .bind(
          projectId,
          owner,
          name,
          fullName,
          access.isPrivate ? 1 : 0,
          access.defaultBranch,
          installationId,
          storagePrefix,
          tokenHash,
          tokenPrefix,
          env.GITHUB_CHECK_CONTEXT || "storydiff",
          user.github_id,
          now,
        )
        .run();

      const origin = publicOriginOf(request, env);
      return json(201, {
        project: {
          id: projectId,
          owner,
          name,
          full_name: fullName,
          is_private: access.isPrivate,
          default_branch: access.defaultBranch,
          installation_id: installationId,
          token_prefix: tokenPrefix,
          created_at: now,
        },
        project_token: rawToken,
        cloud_url: origin,
      });
    }

    // Project-scoped routes: /api/projects/:owner/:repo/...
    const projBase = /^\/api\/projects\/([^/]+)\/([^/]+)(\/.*)?$/.exec(path);
    if (projBase) {
      const owner = decodeSegment(projBase[1]!);
      const name = decodeSegment(projBase[2]!);
      const rest = projBase[3] ?? "";
      const project = await findProjectBySlug(env, owner, name);
      const store = new ProjectR2Store(env.BUCKET, project.storage_prefix);

      // GET /api/projects/:owner/:repo (project details + user's permissions)
      if ((rest === "" || rest === "/") && method === "GET") {
        const perms = await ensureProjectAccess(env, project, user, "read");
        return json(200, {
          project: {
            id: project.id,
            owner: project.owner,
            name: project.name,
            full_name: project.full_name,
            is_private: project.is_private === 1,
            default_branch: project.default_branch,
            installation_id: project.installation_id,
            token_prefix: project.token_prefix,
            check_context: project.check_context,
            created_at: project.created_at,
          },
          permissions: perms,
          cloud_url: publicOriginOf(request, env),
          install_url: env.GITHUB_APP_SLUG
            ? `https://github.com/apps/${encodeURIComponent(env.GITHUB_APP_SLUG)}/installations/new`
            : null,
        });
      }

      // DELETE /api/projects/:owner/:repo
      if ((rest === "" || rest === "/") && method === "DELETE") {
        requireCsrfAndSameOrigin(request);
        await ensureProjectAccess(env, project, user, "admin");
        await env.DB.prepare("DELETE FROM projects WHERE id = ?").bind(project.id).run();
        return json(200, { deleted: true });
      }

      // POST /api/projects/:owner/:repo/rotate-token
      if (rest === "/rotate-token" && method === "POST") {
        requireCsrfAndSameOrigin(request);
        await ensureProjectAccess(env, project, user, "admin");
        const rawToken = randomToken("sd_proj_", 24);
        const tokenHash = await sha256Hex(rawToken);
        const tokenPrefix = rawToken.slice(0, 14);
        await env.DB.prepare("UPDATE projects SET token_hash = ?, token_prefix = ? WHERE id = ?")
          .bind(tokenHash, tokenPrefix, project.id)
          .run();
        return json(200, { project_token: rawToken, token_prefix: tokenPrefix });
      }

      // POST /api/projects/:owner/:repo/sync (backfill D1 build index from R2 & refresh installation_id)
      if (rest === "/sync" && method === "POST") {
        requireCsrfAndSameOrigin(request);
        await ensureProjectAccess(env, project, user, "review");
        const instId = await findRepoInstallationId(env, project.owner, project.name);
        if (instId !== null && instId !== project.installation_id) {
          await env.DB.prepare("UPDATE projects SET installation_id = ? WHERE id = ?")
            .bind(instId, project.id)
            .run();
        }
        const ids = (await store.listBuildIds()).reverse().slice(0, 25);
        let synced = 0;
        for (const id of ids) {
          try {
            const loaded = await store.loadBuild(id);
            if (loaded) {
              await indexBuildInD1(env, project, loaded);
              synced++;
            }
          } catch {
            // Skip corrupt historical build.
          }
        }
        return json(200, { synced, installation_id: instId ?? project.installation_id });
      }

      // GET /api/projects/:owner/:repo/builds
      if (rest === "/builds" && method === "GET") {
        await ensureProjectAccess(env, project, user, "read");
        const statusFilter = url.searchParams.get("status")?.trim() || "";
        const branchFilter = url.searchParams.get("branch")?.trim() || "";
        const prParam = url.searchParams.get("pr")?.trim() || "";
        const rawLimit = Number.parseInt(url.searchParams.get("limit") ?? "40", 10);
        const limit = Number.isFinite(rawLimit) ? Math.min(Math.max(rawLimit, 1), 100) : 40;

        const clauses = ["project_id = ?"];
        const binds: unknown[] = [project.id];
        if (statusFilter && statusFilter !== "all") {
          clauses.push("status = ?");
          binds.push(statusFilter);
        }
        if (branchFilter) {
          clauses.push("branch = ?");
          binds.push(branchFilter);
        }
        if (prParam && /^\d+$/.test(prParam)) {
          clauses.push("pr_number = ?");
          binds.push(Number.parseInt(prParam, 10));
        }
        binds.push(limit);

        const { results } = await env.DB.prepare(
          `SELECT * FROM builds WHERE ${clauses.join(" AND ")} ORDER BY build_id DESC LIMIT ?`,
        )
          .bind(...binds)
          .all<BuildIndexRow>();

        return json(200, { builds: results.map(formatBuildRow) });
      }

      // GET /api/projects/:owner/:repo/builds/:id
      const buildDetailMatch = /^\/builds\/([^/]+)$/.exec(rest);
      if (buildDetailMatch && method === "GET") {
        const perms = await ensureProjectAccess(env, project, user, "read");
        const buildId = decodeSegment(buildDetailMatch[1]!);
        const loaded = await store.loadBuild(buildId);
        if (!loaded) return json(404, { error: `build ${buildId} not found` });
        const blobBase = `/api/projects/${encodeURIComponent(project.owner)}/${encodeURIComponent(project.name)}/blobs`;
        return json(200, {
          ...buildDetail(loaded, (id) => `${blobBase}/${id}`),
          permissions: perms,
        });
      }

      // POST /api/projects/:owner/:repo/builds/:id/reviews
      const reviewMatch = /^\/builds\/([^/]+)\/reviews$/.exec(rest);
      if (reviewMatch && method === "POST") {
        requireCsrfAndSameOrigin(request);
        await ensureProjectAccess(env, project, user, "review");
        const buildId = decodeSegment(reviewMatch[1]!);
        const obj = await readJsonObject(request);
        const allowedKeys = new Set(["decision", "all", "keys", "comment"]);
        for (const k of Object.keys(obj)) {
          if (!allowedKeys.has(k)) throw new HttpError(400, `unknown review field ${JSON.stringify(k)}`);
        }
        const decision = obj.decision;
        if (decision !== "accept" && decision !== "reject" && decision !== "reset") {
          throw new HttpError(400, "decision must be accept, reject, or reset");
        }
        if (obj.all !== undefined && typeof obj.all !== "boolean") {
          throw new HttpError(400, "all must be a boolean");
        }
        if (obj.keys !== undefined && (!Array.isArray(obj.keys) || !obj.keys.every((k) => typeof k === "string"))) {
          throw new HttpError(400, "keys must be an array of snapshot keys");
        }
        let comment: string | null = null;
        if (obj.comment !== undefined) {
          if (typeof obj.comment !== "string") throw new HttpError(400, "comment must be a string");
          assertWellFormed("comment", obj.comment);
          if (obj.comment.length > MAX_COMMENT_LEN) {
            throw new HttpError(400, `comment exceeds ${MAX_COMMENT_LEN} characters`);
          }
          comment = obj.comment.trim() || null;
        }

        let keys: string[] | null;
        if (obj.all === true && obj.keys === undefined) {
          keys = null;
        } else if (obj.all !== true && Array.isArray(obj.keys) && obj.keys.length > 0) {
          for (const k of obj.keys as string[]) {
            assertWellFormed("keys", k);
            if (!parseSnapshotKey(k)) throw new HttpError(400, `invalid snapshot key ${JSON.stringify(k)}`);
          }
          keys = obj.keys as string[];
        } else {
          throw new HttpError(400, "pass exactly one of all: true or a non-empty keys list");
        }

        const outcome = await store.appendReview(
          buildId,
          decision as Decision,
          keys,
          { kind: "human", name: user!.login },
          comment,
        );
        await indexBuildInD1(env, project, outcome.build);

        const existing = await env.DB.prepare(
          "SELECT check_run_id, comment_id FROM builds WHERE project_id = ? AND build_id = ?",
        )
          .bind(project.id, buildId)
          .first<{ check_run_id: number | null; comment_id: number | null }>();

        const origin = publicOriginOf(request, env);
        const github = await syncProjectBuildToGithub({
          env,
          project,
          build: outcome.build,
          existingCheckRunId: existing?.check_run_id,
          existingCommentId: existing?.comment_id,
          reportUrl: buildUrlFor(origin, project, buildId),
        });

        const blobBase = `/api/projects/${encodeURIComponent(project.owner)}/${encodeURIComponent(project.name)}/blobs`;
        return json(201, {
          event: outcome.event,
          build: buildDetail(outcome.build, (id) => `${blobBase}/${id}`),
          github,
        });
      }

      // GET /api/projects/:owner/:repo/blobs/:blobId
      const blobMatch = /^\/blobs\/([^/]+)$/.exec(rest);
      if (blobMatch && method === "GET") {
        await ensureProjectAccess(env, project, user, "read");
        const blobId = decodeSegment(blobMatch[1]!);
        const obj = await store.getBlob(blobId);
        if (!obj) return json(404, { error: `blob ${blobId} not found` });
        const cache = project.is_private
          ? "private, max-age=3600"
          : "public, max-age=31536000, immutable";
        return withSecurityHeaders(
          new Response(obj.body, {
            status: 200,
            headers: {
              "Content-Type": "image/png",
              "Cache-Control": cache,
            },
          }),
        );
      }
    }

    if (path.startsWith("/api/") || path.startsWith("/auth/")) {
      return json(404, { error: "not found" });
    }

    if (env.ASSETS) {
      const assetRes = await env.ASSETS.fetch(request);
      return withSecurityHeaders(assetRes);
    }
    return json(404, { error: "assets binding not configured" });
  } catch (err) {
    if (err instanceof HttpError) {
      return json(err.status, { error: err.message });
    }
    return json(500, { error: err instanceof Error ? err.message : String(err) });
  }
}

export default {
  fetch(request: Request, env: CloudEnv): Promise<Response> {
    return handleRequest(request, env);
  },
};
