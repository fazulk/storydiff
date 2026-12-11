import { buildDetail, buildListItem, parseSnapshotKey } from "./fold.ts";
import { syncBuildToGithub } from "./github.ts";
import { R2Store, StoreHttpError } from "./store.ts";
import type { Decision, WorkerEnv } from "./types.ts";

const WORKER_VERSION = "0.2.0";
const CSRF_HEADER = "x-storydiff-request";
const MAX_BODY_BYTES = 64 * 1024;
const MAX_REVIEWER_LEN = 200;
const MAX_COMMENT_LEN = 10_000;
const CONTENT_SECURITY_POLICY =
  "default-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; " +
  "script-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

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

function jsonResponse(status: number, body: unknown): Response {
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

async function constantTimeEqual(a: string, b: string): Promise<boolean> {
  const enc = new TextEncoder();
  const [da, db] = await Promise.all([
    crypto.subtle.digest("SHA-256", enc.encode(a)),
    crypto.subtle.digest("SHA-256", enc.encode(b)),
  ]);
  const ba = new Uint8Array(da);
  const bb = new Uint8Array(db);
  let diff = 0;
  for (let i = 0; i < ba.length; i++) {
    diff |= ba[i]! ^ bb[i]!;
  }
  return diff === 0 && a.length === b.length;
}

function isReadOnly(env: WorkerEnv): boolean {
  return (env.READ_ONLY ?? "").toLowerCase() === "true";
}

function configuredToken(env: WorkerEnv): string | null {
  const raw = env.REVIEW_API_TOKEN;
  return raw && raw.length > 0 ? raw : null;
}

async function authorizeMutation(request: Request, env: WorkerEnv): Promise<void> {
  if (isReadOnly(env)) {
    throw new StoreHttpError(403, "this dashboard is read-only; review with `storydiff review`");
  }
  const expectedToken = configuredToken(env);
  if (!expectedToken) {
    throw new StoreHttpError(
      403,
      "review writes are disabled until REVIEW_API_TOKEN is configured on this Worker",
    );
  }
  if (request.headers.get(CSRF_HEADER) !== "1") {
    throw new StoreHttpError(403, "missing X-Storydiff-Request: 1 header");
  }
  const origin = request.headers.get("origin");
  if (origin !== null) {
    const reqUrl = new URL(request.url);
    if (origin !== reqUrl.origin) {
      throw new StoreHttpError(403, "cross-origin review requests are refused");
    }
  }
  const auth = request.headers.get("authorization") ?? "";
  const presented = auth.startsWith("Bearer ") ? auth.slice("Bearer ".length) : "";
  if (!presented || !(await constantTimeEqual(presented, expectedToken))) {
    throw new StoreHttpError(401, "a valid `Authorization: Bearer <token>` header is required");
  }
}

interface ReviewRequest {
  decision: Decision;
  all?: boolean;
  keys?: string[];
  reviewer?: string;
  comment?: string;
}

async function readBoundedBytes(request: Request, limit: number): Promise<Uint8Array> {
  const declared = Number.parseInt(request.headers.get("content-length") ?? "", 10);
  if (Number.isFinite(declared) && declared > limit) {
    throw new StoreHttpError(413, "review request body is too large");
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
        throw new StoreHttpError(413, "review request body is too large");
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

function assertWellFormed(field: string, value: string): void {
  if (!value.isWellFormed()) {
    throw new StoreHttpError(400, `${field} contains invalid UTF-16 surrogate code units`);
  }
}

async function parseReviewRequest(request: Request): Promise<ReviewRequest> {
  const contentType = (request.headers.get("content-type") ?? "").split(";")[0]?.trim().toLowerCase();
  if (contentType !== "application/json") {
    throw new StoreHttpError(415, "expected Content-Type: application/json");
  }
  const raw = await readBoundedBytes(request, MAX_BODY_BYTES);
  let parsed: unknown;
  try {
    parsed = JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(raw));
  } catch (err) {
    throw new StoreHttpError(400, `invalid review request JSON: ${String(err)}`);
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new StoreHttpError(400, "review request must be a JSON object");
  }
  const obj = parsed as Record<string, unknown>;
  const allowedKeys = new Set(["decision", "all", "keys", "reviewer", "comment"]);
  for (const key of Object.keys(obj)) {
    if (!allowedKeys.has(key)) {
      throw new StoreHttpError(400, `unknown review field ${JSON.stringify(key)}`);
    }
  }
  const decision = obj.decision;
  if (decision !== "accept" && decision !== "reject" && decision !== "reset") {
    throw new StoreHttpError(400, "decision must be one of accept, reject, reset");
  }
  if (obj.all !== undefined && typeof obj.all !== "boolean") {
    throw new StoreHttpError(400, "all must be a boolean");
  }
  if (obj.keys !== undefined && (!Array.isArray(obj.keys) || !obj.keys.every((k) => typeof k === "string"))) {
    throw new StoreHttpError(400, "keys must be an array of snapshot keys");
  }
  if (obj.reviewer !== undefined && typeof obj.reviewer !== "string") {
    throw new StoreHttpError(400, "reviewer must be a string");
  }
  if (obj.comment !== undefined && typeof obj.comment !== "string") {
    throw new StoreHttpError(400, "comment must be a string");
  }
  if (typeof obj.reviewer === "string") {
    assertWellFormed("reviewer", obj.reviewer);
    if (obj.reviewer.length > MAX_REVIEWER_LEN) {
      throw new StoreHttpError(400, `reviewer is longer than ${MAX_REVIEWER_LEN} characters`);
    }
  }
  if (typeof obj.comment === "string") {
    assertWellFormed("comment", obj.comment);
    if (obj.comment.length > MAX_COMMENT_LEN) {
      throw new StoreHttpError(400, `comment is longer than ${MAX_COMMENT_LEN} characters`);
    }
  }
  if (Array.isArray(obj.keys)) {
    for (const key of obj.keys as string[]) {
      assertWellFormed("keys", key);
    }
  }
  return {
    decision,
    all: obj.all as boolean | undefined,
    keys: obj.keys as string[] | undefined,
    reviewer: obj.reviewer as string | undefined,
    comment: obj.comment as string | undefined,
  };
}

function nonEmpty(value?: string): string | null {
  const trimmed = value?.trim();
  return trimmed ? trimmed : null;
}

export async function handleRequest(request: Request, env: WorkerEnv): Promise<Response> {
  const url = new URL(request.url);
  const path = url.pathname;
  const method = request.method.toUpperCase();

  try {
    if (path === "/api/health" && method === "GET") {
      const token = configuredToken(env);
      const readOnly = isReadOnly(env) || !token;
      return jsonResponse(200, {
        ok: true,
        version: WORKER_VERSION,
        read_only: readOnly,
        auth_required: Boolean(token),
        default_reviewer: env.DEFAULT_REVIEWER || "web",
        github_sync_enabled: Boolean(env.GITHUB_TOKEN),
      });
    }

    const store = new R2Store(env.BUCKET, env.STORE_PREFIX);

    if (path === "/api/builds" && method === "GET") {
      const rawLimit = Number.parseInt(url.searchParams.get("limit") ?? "30", 10);
      const limit = Number.isFinite(rawLimit) ? Math.min(Math.max(rawLimit, 1), 100) : 30;
      const ids = (await store.listBuildIds()).reverse().slice(0, limit);
      const builds = [];
      let unreadable = 0;
      const batchSize = 6;
      for (let i = 0; i < ids.length; i += batchSize) {
        const chunk = ids.slice(i, i + batchSize);
        const loaded = await Promise.all(
          chunk.map(async (id) => {
            try {
              return { ok: true as const, build: await store.loadBuild(id) };
            } catch {
              return { ok: false as const, build: null };
            }
          }),
        );
        for (const item of loaded) {
          if (!item.ok) unreadable++;
          else if (item.build) builds.push(buildListItem(item.build));
        }
      }
      return jsonResponse(200, { builds, unreadable });
    }

    const buildMatch = /^\/api\/builds\/([^/]+)$/.exec(path);
    if (buildMatch && method === "GET") {
      const id = decodeURIComponent(buildMatch[1]!);
      const build = await store.loadBuild(id);
      if (!build) {
        return jsonResponse(404, { error: `build ${id} not found` });
      }
      return jsonResponse(200, buildDetail(build));
    }

    const reviewMatch = /^\/api\/builds\/([^/]+)\/reviews$/.exec(path);
    if (reviewMatch && method === "POST") {
      await authorizeMutation(request, env);
      const id = decodeURIComponent(reviewMatch[1]!);
      const body = await parseReviewRequest(request);
      const all = body.all === true;
      let keys: string[] | null;
      if (all && body.keys === undefined) {
        keys = null;
      } else if (!all && Array.isArray(body.keys) && body.keys.length > 0) {
        for (const k of body.keys) {
          if (!parseSnapshotKey(k)) {
            throw new StoreHttpError(400, `invalid snapshot key ${JSON.stringify(k)}`);
          }
        }
        keys = body.keys;
      } else {
        throw new StoreHttpError(400, "pass exactly one of `all: true` or a non-empty `keys` list");
      }

      const accessEmail = nonEmpty(request.headers.get("cf-access-authenticated-user-email") ?? undefined);
      const reviewerName =
        accessEmail ?? nonEmpty(body.reviewer) ?? nonEmpty(env.DEFAULT_REVIEWER) ?? "web";
      const outcome = await store.appendReview(
        id,
        body.decision,
        keys,
        { kind: "human", name: reviewerName },
        nonEmpty(body.comment),
      );

      let reportOrigin = url.origin;
      if (env.PUBLIC_URL) {
        try {
          const parsedPublic = new URL(env.PUBLIC_URL);
          if (parsedPublic.protocol === "https:" || parsedPublic.protocol === "http:") {
            reportOrigin = parsedPublic.origin;
          }
        } catch {
          // Fall back to request origin when PUBLIC_URL is malformed.
        }
      }
      const reportUrl = `${reportOrigin}/#build=${outcome.build.header.id}`;
      const github = await syncBuildToGithub({
        build: outcome.build,
        token: env.GITHUB_TOKEN,
        allowedRepo: env.GITHUB_REPO,
        context: env.GITHUB_CHECK_CONTEXT || "storydiff",
        apiBase: env.GITHUB_API_URL || "https://api.github.com",
        reportUrl,
      });

      return jsonResponse(201, {
        event: outcome.event,
        build: buildDetail(outcome.build),
        github,
      });
    }

    const blobMatch = /^\/api\/blobs\/([^/]+)$/.exec(path);
    if (blobMatch && method === "GET") {
      const blobId = decodeURIComponent(blobMatch[1]!);
      const obj = await store.getBlob(blobId);
      if (!obj) {
        return jsonResponse(404, { error: `blob ${blobId} not found` });
      }
      return withSecurityHeaders(
        new Response(obj.body, {
          status: 200,
          headers: {
            "Content-Type": "image/png",
            "Cache-Control": "public, max-age=31536000, immutable",
          },
        }),
      );
    }

    if (path.startsWith("/api/")) {
      return jsonResponse(404, { error: "not found" });
    }

    if (env.ASSETS) {
      const assetRes = await env.ASSETS.fetch(request);
      return withSecurityHeaders(assetRes);
    }
    return jsonResponse(404, { error: "assets binding not configured" });
  } catch (err) {
    if (err instanceof StoreHttpError) {
      return jsonResponse(err.status, { error: err.message });
    }
    return jsonResponse(500, { error: err instanceof Error ? err.message : String(err) });
  }
}

export default {
  fetch(request: Request, env: WorkerEnv): Promise<Response> {
    return handleRequest(request, env);
  },
};
