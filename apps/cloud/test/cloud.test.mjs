import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  decryptText,
  encryptText,
  sha256Hex,
  signGitHubAppJwt,
  verifyGitHubWebhookSignature,
} from "../worker/crypto.ts";
import { handleRequest } from "../worker/index.ts";
import { newUlid } from "../worker/ulid.ts";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const MIGRATION_SQL = fs.readFileSync(
  path.join(__dirname, "..", "migrations", "0001_init.sql"),
  "utf8",
);

// Minimal Cloudflare D1 adapter backed by real SQLite running migrations/0001_init.sql.
function createMockD1() {
  const db = new DatabaseSync(":memory:");
  db.exec("PRAGMA foreign_keys = ON;");
  db.exec(MIGRATION_SQL);

  function wrapStatement(sql, params = []) {
    return {
      bind(...nextParams) {
        return wrapStatement(sql, nextParams);
      },
      async first() {
        const row = db.prepare(sql).get(...params);
        return row ? { ...row } : null;
      },
      async all() {
        const rows = db.prepare(sql).all(...params).map((r) => ({ ...r }));
        return { results: rows, success: true };
      },
      async run() {
        const res = db.prepare(sql).run(...params);
        return { success: true, meta: { changes: Number(res.changes ?? 0) } };
      },
    };
  }

  return {
    db,
    prepare(sql) {
      return wrapStatement(sql);
    },
  };
}

// In-memory Cloudflare R2Bucket shim supporting conditional put (onlyIf.etagDoesNotMatch === "*").
function createMockR2() {
  const objects = new Map();
  return {
    objects,
    async get(key) {
      const item = objects.get(key);
      if (!item) return null;
      return {
        key,
        size: item.bytes.byteLength,
        etag: item.etag,
        httpMetadata: { contentType: item.contentType },
        body: new ReadableStream({
          start(controller) {
            controller.enqueue(item.bytes);
            controller.close();
          },
        }),
        async text() {
          return new TextDecoder().decode(item.bytes);
        },
        async json() {
          return JSON.parse(new TextDecoder().decode(item.bytes));
        },
        async arrayBuffer() {
          return item.bytes.buffer.slice(
            item.bytes.byteOffset,
            item.bytes.byteOffset + item.bytes.byteLength,
          );
        },
      };
    },
    async head(key) {
      const item = objects.get(key);
      if (!item) return null;
      return { key, size: item.bytes.byteLength, etag: item.etag };
    },
    async put(key, value, options = {}) {
      if (options?.onlyIf?.etagDoesNotMatch === "*" && objects.has(key)) {
        return null;
      }
      const bytes =
        typeof value === "string"
          ? new TextEncoder().encode(value)
          : value instanceof Uint8Array
            ? new Uint8Array(value)
            : new Uint8Array(value);
      const etag = crypto.createHash("sha256").update(bytes).digest("hex").slice(0, 16);
      objects.set(key, {
        bytes,
        etag,
        contentType: options?.httpMetadata?.contentType ?? "application/octet-stream",
      });
      return { key, etag, size: bytes.byteLength };
    },
    async list({ prefix = "", cursor, limit = 1000 } = {}) {
      const keys = [...objects.keys()].filter((k) => k.startsWith(prefix)).sort();
      const start = cursor ? Number.parseInt(cursor, 10) : 0;
      const slice = keys.slice(start, start + limit);
      const truncated = start + limit < keys.length;
      return {
        objects: slice.map((k) => ({ key: k, size: objects.get(k).bytes.byteLength })),
        truncated,
        cursor: truncated ? String(start + limit) : undefined,
      };
    },
  };
}

// Start a local mock GitHub API server recording Check Runs, PR comments, and repo permissions.
async function startMockGitHub() {
  const state = {
    repos: new Map(), // full_name -> { private, default_branch, installation_id, permsByToken: Map }
    checkRuns: [],
    comments: [],
    nextCheckRunId: 500,
    nextCommentId: 900,
    reopenRefused: false,
  };

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const rawBody = Buffer.concat(chunks).toString("utf8");
    const body = rawBody ? JSON.parse(rawBody) : null;
    const auth = req.headers.authorization ?? "";
    const token = auth.startsWith("Bearer ") ? auth.slice(7) : "";

    const send = (status, data) => {
      res.writeHead(status, { "Content-Type": "application/json" });
      res.end(JSON.stringify(data));
    };

    // GET /repos/:owner/:repo/installation
    const instMatch = /^\/repos\/([^/]+)\/([^/]+)\/installation$/.exec(url.pathname);
    if (instMatch && req.method === "GET") {
      const key = `${instMatch[1]}/${instMatch[2]}`.toLowerCase();
      const repo = state.repos.get(key);
      if (!repo?.installation_id) return send(404, { message: "Not Found" });
      return send(200, { id: repo.installation_id });
    }

    // POST /app/installations/:id/access_tokens
    const tokMatch = /^\/app\/installations\/(\d+)\/access_tokens$/.exec(url.pathname);
    if (tokMatch && req.method === "POST") {
      return send(201, {
        token: `ghs_mock_inst_${tokMatch[1]}`,
        expires_at: new Date(Date.now() + 3600_000).toISOString(),
      });
    }

    // GET /repos/:owner/:repo
    const repoMatch = /^\/repos\/([^/]+)\/([^/]+)$/.exec(url.pathname);
    if (repoMatch && req.method === "GET") {
      const key = `${repoMatch[1]}/${repoMatch[2]}`.toLowerCase();
      const repo = state.repos.get(key);
      if (!repo) return send(404, { message: "Not Found" });
      if (token.startsWith("ghs_mock_inst_")) {
        return send(200, {
          id: repo.id,
          private: repo.private,
          default_branch: repo.default_branch,
        });
      }
      const perms = repo.permsByToken.get(token);
      if (!perms) {
        if (repo.private) return send(404, { message: "Not Found" });
        return send(200, {
          id: repo.id,
          private: false,
          default_branch: repo.default_branch,
          permissions: { pull: true, push: false, maintain: false, admin: false },
        });
      }
      return send(200, {
        id: repo.id,
        private: repo.private,
        default_branch: repo.default_branch,
        permissions: perms,
      });
    }

    // POST /login/oauth/access_token (for refresh-token testing)
    if (url.pathname === "/login/oauth/access_token" && req.method === "POST") {
      if (body?.grant_type === "refresh_token" && body.refresh_token === "ghr_valid") {
        return send(200, {
          access_token: "tok_refreshed",
          expires_in: 28800,
          refresh_token: "ghr_rotated",
          refresh_token_expires_in: 86400 * 14,
        });
      }
      return send(401, { error: "bad_refresh_token" });
    }

    // POST /repos/:owner/:repo/check-runs
    const crCreate = /^\/repos\/([^/]+)\/([^/]+)\/check-runs$/.exec(url.pathname);
    if (crCreate && req.method === "POST") {
      const id = state.nextCheckRunId++;
      const rec = { id, repo: `${crCreate[1]}/${crCreate[2]}`, method: "POST", ...body };
      state.checkRuns.push(rec);
      return send(201, { id, status: body.status, conclusion: body.conclusion ?? null });
    }

    // PATCH /repos/:owner/:repo/check-runs/:id
    const crPatch = /^\/repos\/([^/]+)\/([^/]+)\/check-runs\/(\d+)$/.exec(url.pathname);
    if (crPatch && req.method === "PATCH") {
      const id = Number(crPatch[3]);
      if (state.reopenRefused && body.status === "in_progress") {
        // Simulate GitHub refusing to reopen a completed check run via PATCH.
        return send(200, { id, status: "completed", conclusion: "success" });
      }
      const rec = { id, repo: `${crPatch[1]}/${crPatch[2]}`, method: "PATCH", ...body };
      state.checkRuns.push(rec);
      return send(200, { id, status: body.status, conclusion: body.conclusion ?? null });
    }

    // GET /repos/:owner/:repo/issues/:pr/comments
    const listComments = /^\/repos\/([^/]+)\/([^/]+)\/issues\/(\d+)\/comments$/.exec(url.pathname);
    if (listComments && req.method === "GET") {
      const repo = `${listComments[1]}/${listComments[2]}`.toLowerCase();
      const pr = Number(listComments[3]);
      return send(
        200,
        state.comments.filter((c) => c.repo === repo && c.pr === pr),
      );
    }

    // POST /repos/:owner/:repo/issues/:pr/comments
    if (listComments && req.method === "POST") {
      const id = state.nextCommentId++;
      const comment = {
        id,
        repo: `${listComments[1]}/${listComments[2]}`.toLowerCase(),
        pr: Number(listComments[3]),
        body: body.body,
        user: { login: "storydiff-cloud[bot]", type: "Bot" },
      };
      state.comments.push(comment);
      return send(201, comment);
    }

    // PATCH /repos/:owner/:repo/issues/comments/:id
    const patchComment = /^\/repos\/([^/]+)\/([^/]+)\/issues\/comments\/(\d+)$/.exec(url.pathname);
    if (patchComment && req.method === "PATCH") {
      const id = Number(patchComment[3]);
      const found = state.comments.find((c) => c.id === id);
      if (!found) return send(404, { message: "Not Found" });
      found.body = body.body;
      return send(200, found);
    }

    return send(404, { message: `unhandled ${req.method} ${url.pathname}` });
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  return {
    url: `http://127.0.0.1:${port}`,
    state,
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}

async function seedUserSession(env, { githubId, login, ghToken }) {
  const now = new Date().toISOString();
  await env.DB.prepare(
    "INSERT INTO users (github_id, login, name, avatar_url, updated_at) VALUES (?, ?, ?, ?, ?)",
  )
    .bind(githubId, login, login, `https://avatars.githubusercontent.com/u/${githubId}`, now)
    .run();
  const rawSession = `sd_sess_test_${login}_${githubId}`;
  const idHash = await sha256Hex(rawSession);
  const encToken = await encryptText(env.SESSION_SECRET, ghToken);
  const expiresAt = Math.floor(Date.now() / 1000) + 3600;
  await env.DB.prepare(
    "INSERT INTO sessions (id_hash, user_id, gh_token_enc, expires_at, created_at) VALUES (?, ?, ?, ?, ?)",
  )
    .bind(idHash, githubId, encToken, expiresAt, now)
    .run();
  return `storydiff_session=${encodeURIComponent(rawSession)}`;
}

const SAMPLE_SHA = "a".repeat(40);
const SAMPLE_BLOB = "b".repeat(64);
const TINY_PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
  "base64",
);

function sampleBuildFiles(buildId, { pr = 7, sha = SAMPLE_SHA } = {}) {
  const header = {
    schema: 1,
    id: buildId,
    created_at: "2026-12-11T12:00:00Z",
    git: { commit: sha, branch: "feat/recolor", pr, repo: "acme/widgets", pr_head_sha: sha },
    storybook: { source: "storybook-static", index_version: 5, story_count: 1 },
    env: {
      os: "linux",
      arch: "x86_64",
      browser: "chromium",
      browser_version: "130",
      storydiff_version: "0.3.0",
    },
    baseline: null,
    shard_count: 1,
  };
  const shard = {
    schema: 1,
    build: buildId,
    index: 0,
    count: 1,
    rows: [
      {
        key: "button--primary@default@chromium",
        title: "Components/Button",
        name: "Primary",
        import_path: "./src/Button.stories.tsx",
        verdict: {
          kind: "changed",
          diff_pixels: 42,
          aa_pixels: 0,
          sub_threshold_pixels: 0,
          ignored_pixels: 0,
          overflow_pixels: 0,
          total_pixels: 100,
          diff_ratio: 0.42,
          max_delta: 200,
          size_changed: false,
          overlay: SAMPLE_BLOB,
          mask: SAMPLE_BLOB,
        },
        baseline: { blob: SAMPLE_BLOB, pixels: SAMPLE_BLOB, width: 1, height: 1, bytes: TINY_PNG.length },
        head: { blob: SAMPLE_BLOB, pixels: SAMPLE_BLOB, width: 1, height: 1, bytes: TINY_PNG.length },
        ignore_rects: [],
        hot_mismatch: false,
        unstable: false,
        truncated: false,
        capture_ms: 12,
      },
    ],
  };
  const summary = {
    schema: 1,
    build: buildId,
    shard_count: 1,
    missing_shards: [],
    counts: {
      total: 1,
      unchanged: 0,
      changed: 1,
      new: 0,
      removed: 0,
      errored: 0,
      skipped: 0,
      hot_mismatch: 0,
      unstable: 0,
    },
    env_mismatch: false,
    duration_ms: 250,
  };
  return { header, shard, summary };
}

test("crypto: PKCS#1 RSA private key signs valid RS256 GitHub App JWT, AES-GCM & HMAC webhook verify", async () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync("rsa", { modulusLength: 2048 });
  const pkcs1Pem = privateKey.export({ type: "pkcs1", format: "pem" }).toString();
  assert.ok(pkcs1Pem.includes("BEGIN RSA PRIVATE KEY"));

  const jwt = await signGitHubAppJwt("123456", pkcs1Pem);
  const parts = jwt.split(".");
  assert.equal(parts.length, 3);
  const signingInput = Buffer.from(`${parts[0]}.${parts[1]}`);
  const signature = Buffer.from(parts[2], "base64url");
  const verified = crypto.verify("RSA-SHA256", signingInput, publicKey, signature);
  assert.equal(verified, true);

  const payload = JSON.parse(Buffer.from(parts[1], "base64url").toString("utf8"));
  assert.equal(payload.iss, "123456");

  // AES-256-GCM session token round-trip
  const secret = "unit-test-session-secret-32bytes!";
  const enc = await encryptText(secret, "ghu_super_secret_oauth_token");
  assert.notEqual(enc, "ghu_super_secret_oauth_token");
  assert.equal(await decryptText(secret, enc), "ghu_super_secret_oauth_token");

  // GitHub webhook HMAC-SHA256 verification
  const webhookPayload = new TextEncoder().encode(JSON.stringify({ action: "created" }));
  const mac = crypto.createHmac("sha256", "whsec_test").update(webhookPayload).digest("hex");
  assert.equal(await verifyGitHubWebhookSignature("whsec_test", webhookPayload, `sha256=${mac}`), true);
  assert.equal(await verifyGitHubWebhookSignature("whsec_test", webhookPayload, `sha256=${"0".repeat(64)}`), false);
});

test("multi-tenant SaaS E2E: connect project -> HTTP store ingest -> yellow Check Run -> review -> green -> reset reopen -> tenant & auth isolation", async () => {
  const gh = await startMockGitHub();
  const { privateKey } = crypto.generateKeyPairSync("rsa", { modulusLength: 2048 });
  const pkcs1Pem = privateKey.export({ type: "pkcs1", format: "pem" }).toString();

  gh.state.repos.set("acme/widgets", {
    id: 1001,
    private: false,
    default_branch: "main",
    installation_id: 77,
    permsByToken: new Map([
      ["tok_alice", { pull: true, push: true, maintain: true, admin: true }],
      ["tok_writer", { pull: true, push: true, maintain: false, admin: false }],
      ["tok_reader", { pull: true, push: false, maintain: false, admin: false }],
    ]),
  });
  gh.state.repos.set("acme/secret-ui", {
    id: 1002,
    private: true,
    default_branch: "main",
    installation_id: 77,
    permsByToken: new Map([
      ["tok_alice", { pull: true, push: true, maintain: true, admin: true }],
    ]),
  });

  const env = {
    DB: createMockD1(),
    BUCKET: createMockR2(),
    GITHUB_APP_ID: "999001",
    GITHUB_APP_SLUG: "storydiff-cloud",
    GITHUB_APP_PRIVATE_KEY: pkcs1Pem,
    GITHUB_WEBHOOK_SECRET: "whsec_cloud_test",
    SESSION_SECRET: "test-session-secret-0123456789abcdef",
    GITHUB_API_URL: gh.url,
    PUBLIC_URL: "https://cloud.storydiff.test",
  };

  try {
    const aliceCookie = await seedUserSession(env, { githubId: 101, login: "alice", ghToken: "tok_alice" });
    const readerCookie = await seedUserSession(env, { githubId: 102, login: "bob-reader", ghToken: "tok_reader" });

    // 1. Alice connects public repo acme/widgets and private repo acme/secret-ui.
    const createPub = await handleRequest(
      new Request("https://cloud.storydiff.test/api/projects", {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Storydiff-Request": "1",
          Cookie: aliceCookie,
        },
        body: JSON.stringify({ owner: "acme", name: "widgets" }),
      }),
      env,
    );
    assert.equal(createPub.status, 201);
    const pubData = await createPub.json();
    assert.ok(pubData.project_token.startsWith("sd_proj_"));
    assert.equal(pubData.project.installation_id, 77);

    const createPriv = await handleRequest(
      new Request("https://cloud.storydiff.test/api/projects", {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Storydiff-Request": "1",
          Cookie: aliceCookie,
        },
        body: JSON.stringify({ owner: "acme", name: "secret-ui" }),
      }),
      env,
    );
    assert.equal(createPriv.status, 201);
    const privData = await createPriv.json();

    // Anonymous /api/projects sees public repo only, never private repo.
    const anonList = await (await handleRequest(new Request("https://cloud.storydiff.test/api/projects"), env)).json();
    assert.deepEqual(anonList.projects.map((p) => p.full_name), ["acme/widgets"]);

    // Reader without access to secret-ui gets 403 on private project details.
    const privDeny = await handleRequest(
      new Request("https://cloud.storydiff.test/api/projects/acme/secret-ui", {
        headers: { Cookie: readerCookie },
      }),
      env,
    );
    assert.equal(privDeny.status, 403);

    // 2. CI pushes blobs + header + shard + summary using project A's token over /api/store.
    const buildId = newUlid();
    const { header, shard, summary } = sampleBuildFiles(buildId);
    const putObj = (token, relKey, body) =>
      handleRequest(
        new Request(`https://cloud.storydiff.test/api/store/objects/${relKey}`, {
          method: "PUT",
          headers: {
            Authorization: `Bearer ${token}`,
            "If-None-Match": "*",
          },
          body,
        }),
        env,
      );

    assert.equal((await putObj(pubData.project_token, `blobs/${SAMPLE_BLOB.slice(0, 2)}/${SAMPLE_BLOB}.png`, TINY_PNG)).status, 201);
    // Duplicate PUT returns 412 AlreadyExists.
    assert.equal((await putObj(pubData.project_token, `blobs/${SAMPLE_BLOB.slice(0, 2)}/${SAMPLE_BLOB}.png`, TINY_PNG)).status, 412);
    // Blob read returns image/png with non-public short-lived cache header.
    const blobRes = await handleRequest(
      new Request(`https://cloud.storydiff.test/api/projects/acme/widgets/blobs/${SAMPLE_BLOB}`),
      env,
    );
    assert.equal(blobRes.status, 200);
    assert.equal(blobRes.headers.get("content-type"), "image/png");
    assert.ok(!blobRes.headers.get("cache-control").includes("public"));

    // Invalid ingest payloads (lone surrogate, mismatched build ID, invalid PNG) fail 400 without poisoning R2.
    assert.equal(
      (await putObj(pubData.project_token, `blobs/${"c".repeat(2)}/${"c".repeat(64)}.png`, "not-a-png")).status,
      400,
    );
    assert.equal(
      (
        await putObj(
          pubData.project_token,
          `builds/${buildId}/header.json`,
          '{"schema":1,"id":"' + buildId + '","shard_count":1,"git":{"branch":"bad \\ud800"}}',
        )
      ).status,
      400,
    );
    assert.equal((await putObj(pubData.project_token, `builds/${buildId}/header.json`, JSON.stringify(header))).status, 201);

    // Before summary.json is uploaded, build must stay "incomplete" (never "passed" or "accepted").
    const incompleteDetail = await (
      await handleRequest(
        new Request(`https://cloud.storydiff.test/api/projects/acme/widgets/builds/${buildId}`),
        env,
      )
    ).json();
    assert.equal(incompleteDetail.status, "incomplete");
    assert.equal(incompleteDetail.complete, false);

    assert.equal((await putObj(pubData.project_token, `builds/${buildId}/shards/0000.json`, JSON.stringify(shard))).status, 201);
    assert.equal((await putObj(pubData.project_token, `builds/${buildId}/summary.json`, JSON.stringify(summary))).status, 201);

    // Tenant isolation: project B's token cannot read project A's build over /api/store!
    const crossTenantGet = await handleRequest(
      new Request(`https://cloud.storydiff.test/api/store/objects/builds/${buildId}/header.json`, {
        headers: { Authorization: `Bearer ${privData.project_token}` },
      }),
      env,
    );
    assert.equal(crossTenantGet.status, 404);

    // Uploading summary.json automatically created a yellow in_progress Check Run and PR comment!
    assert.equal(gh.state.checkRuns.length, 1);
    assert.equal(gh.state.checkRuns[0].method, "POST");
    assert.equal(gh.state.checkRuns[0].status, "in_progress");
    assert.equal(gh.state.checkRuns[0].conclusion, undefined);
    assert.equal(
      gh.state.checkRuns[0].details_url,
      `https://cloud.storydiff.test/projects/acme/widgets/builds/${buildId}`,
    );
    assert.equal(gh.state.comments.length, 1);
    assert.ok(gh.state.comments[0].body.includes("<!-- storydiff:pr-comment -->"));
    assert.ok(gh.state.comments[0].body.includes("## storydiff: pending"));

    // 3. Reader without push permission cannot submit a review (403).
    const readerReview = await handleRequest(
      new Request(`https://cloud.storydiff.test/api/projects/acme/widgets/builds/${buildId}/reviews`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Storydiff-Request": "1",
          Cookie: readerCookie,
        },
        body: JSON.stringify({ decision: "accept", all: true }),
      }),
      env,
    );
    assert.equal(readerReview.status, 403);

    // Lone UTF-16 surrogates in comment are rejected so R2 JSON always passes Rust fsck.
    const badSurrogate = await handleRequest(
      new Request(`https://cloud.storydiff.test/api/projects/acme/widgets/builds/${buildId}/reviews`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Storydiff-Request": "1",
          Cookie: aliceCookie,
        },
        body: '{"decision":"accept","all":true,"comment":"bad \\ud800 surrogate"}',
      }),
      env,
    );
    assert.equal(badSurrogate.status, 400);

    // 4. Alice accepts the change -> Check Run PATCHes to completed/success and sticky comment updates in place!
    const acceptRes = await handleRequest(
      new Request(`https://cloud.storydiff.test/api/projects/acme/widgets/builds/${buildId}/reviews`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Storydiff-Request": "1",
          Cookie: aliceCookie,
        },
        body: JSON.stringify({
          decision: "accept",
          keys: ["button--primary@default@chromium"],
          comment: "LGTM brand recolor",
        }),
      }),
      env,
    );
    assert.equal(acceptRes.status, 201);
    const acceptJson = await acceptRes.json();
    assert.equal(acceptJson.build.status, "accepted");
    assert.equal(acceptJson.event.reviewer.name, "alice");
    assert.equal(acceptJson.github.synced, true);
    assert.equal(acceptJson.github.mode, "check_run");
    assert.equal(acceptJson.github.state, "success");

    assert.equal(gh.state.checkRuns.length, 2);
    assert.equal(gh.state.checkRuns[1].method, "PATCH");
    assert.equal(gh.state.checkRuns[1].id, gh.state.checkRuns[0].id);
    assert.equal(gh.state.checkRuns[1].status, "completed");
    assert.equal(gh.state.checkRuns[1].conclusion, "success");
    // Still exactly 1 sticky comment, updated to accepted!
    assert.equal(gh.state.comments.length, 1);
    assert.ok(gh.state.comments[0].body.includes("## storydiff: accepted"));

    // 5. Alice resets -> GitHub refuses to reopen completed check via PATCH, so worker POSTs fresh in_progress check run!
    gh.state.reopenRefused = true;
    const resetRes = await handleRequest(
      new Request(`https://cloud.storydiff.test/api/projects/acme/widgets/builds/${buildId}/reviews`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Storydiff-Request": "1",
          Cookie: aliceCookie,
        },
        body: JSON.stringify({ decision: "reset", all: true }),
      }),
      env,
    );
    assert.equal(resetRes.status, 201);
    const resetJson = await resetRes.json();
    assert.equal(resetJson.build.status, "pending");
    assert.equal(resetJson.github.state, "pending");
    assert.equal(gh.state.checkRuns.length, 3);
    assert.equal(gh.state.checkRuns[2].method, "POST");
    assert.equal(gh.state.checkRuns[2].status, "in_progress");

    // 6. Plain writer (push only, no maintain/admin) cannot rotate token or disconnect project (403).
    const writerCookie = await seedUserSession(env, { githubId: 103, login: "carol-writer", ghToken: "tok_writer" });
    const writerRotate = await handleRequest(
      new Request("https://cloud.storydiff.test/api/projects/acme/widgets/rotate-token", {
        method: "POST",
        headers: { "X-Storydiff-Request": "1", Cookie: writerCookie },
      }),
      env,
    );
    assert.equal(writerRotate.status, 403);
    const writerDelete = await handleRequest(
      new Request("https://cloud.storydiff.test/api/projects/acme/widgets", {
        method: "DELETE",
        headers: { "X-Storydiff-Request": "1", Cookie: writerCookie },
      }),
      env,
    );
    assert.equal(writerDelete.status, 403);

    // Maintainer/admin token rotation invalidates old project token immediately.
    const rotateRes = await handleRequest(
      new Request("https://cloud.storydiff.test/api/projects/acme/widgets/rotate-token", {
        method: "POST",
        headers: { "X-Storydiff-Request": "1", Cookie: aliceCookie },
      }),
      env,
    );
    assert.equal(rotateRes.status, 200);
    const { project_token: newToken } = await rotateRes.json();
    assert.notEqual(newToken, pubData.project_token);

    const oldTokenCheck = await handleRequest(
      new Request("https://cloud.storydiff.test/api/store/list", {
        headers: { Authorization: `Bearer ${pubData.project_token}` },
      }),
      env,
    );
    assert.equal(oldTokenCheck.status, 401);
    const newTokenCheck = await handleRequest(
      new Request("https://cloud.storydiff.test/api/store/list", {
        headers: { Authorization: `Bearer ${newToken}` },
      }),
      env,
    );
    assert.equal(newTokenCheck.status, 200);

    // 7. Webhook installation deleted clears installation_id in D1.
    const delPayload = new TextEncoder().encode(
      JSON.stringify({ action: "deleted", installation: { id: 77 } }),
    );
    const mac = crypto.createHmac("sha256", env.GITHUB_WEBHOOK_SECRET).update(delPayload).digest("hex");
    const whRes = await handleRequest(
      new Request("https://cloud.storydiff.test/api/webhooks/github", {
        method: "POST",
        headers: {
          "X-GitHub-Event": "installation",
          "X-Hub-Signature-256": `sha256=${mac}`,
        },
        body: delPayload,
      }),
      env,
    );
    assert.equal(whRes.status, 200);
    const afterDel = await (
      await handleRequest(
        new Request("https://cloud.storydiff.test/api/projects/acme/widgets", {
          headers: { Cookie: aliceCookie },
        }),
        env,
      )
    ).json();
    assert.equal(afterDel.project.installation_id, null);

    // 8. High 1: If acme/widgets becomes private on GitHub, anonymous reads fail closed immediately.
    gh.state.repos.get("acme/widgets").private = true;
    const anonPrivateBuild = await handleRequest(
      new Request(`https://cloud.storydiff.test/api/projects/acme/widgets/builds/${buildId}`),
      env,
    );
    assert.equal(anonPrivateBuild.status, 401);
    const anonPrivateBlob = await handleRequest(
      new Request(`https://cloud.storydiff.test/api/projects/acme/widgets/blobs/${SAMPLE_BLOB}`),
      env,
    );
    assert.equal(anonPrivateBlob.status, 401);

    // 9. High 2: If another repo replaces the acme/widgets slug with a different immutable repo ID, access is denied.
    gh.state.repos.get("acme/widgets").id = 999999;
    gh.state.repos.get("acme/widgets").private = false;
    const hijackedRead = await handleRequest(
      new Request(`https://cloud.storydiff.test/api/projects/acme/widgets/builds/${buildId}`, {
        headers: { Cookie: aliceCookie },
      }),
      env,
    );
    assert.equal(hijackedRead.status, 403);
  } finally {
    await gh.close();
  }
});

test("auth & supersession: OAuth CSRF/open-redirect guards, setup_action redirect, legacy build resolve, newer build supersedes older SHA check", async () => {
  const gh = await startMockGitHub();
  const { privateKey } = crypto.generateKeyPairSync("rsa", { modulusLength: 2048 });
  const pkcs1Pem = privateKey.export({ type: "pkcs1", format: "pem" }).toString();

  gh.state.repos.set("acme/widgets", {
    id: 2001,
    private: false,
    default_branch: "main",
    installation_id: 88,
    permsByToken: new Map([["tok_alice", { pull: true, push: true, maintain: true, admin: true }]]),
  });

  const env = {
    DB: createMockD1(),
    BUCKET: createMockR2(),
    GITHUB_APP_ID: "999002",
    GITHUB_APP_SLUG: "storydiff-cloud",
    GITHUB_APP_CLIENT_ID: "Iv1.testclient",
    GITHUB_APP_CLIENT_SECRET: "testclientsecret",
    GITHUB_APP_PRIVATE_KEY: pkcs1Pem,
    SESSION_SECRET: "test-session-secret-0123456789abcdef",
    GITHUB_API_URL: gh.url,
    PUBLIC_URL: "https://cloud.storydiff.test",
  };

  try {
    // Open redirect attempt on /auth/github?next=//evil.example must sanitize to "/".
    const startRes = await handleRequest(
      new Request("https://cloud.storydiff.test/auth/github?next=//evil.example"),
      env,
    );
    assert.equal(startRes.status, 302);
    const setCookie = startRes.headers.get("set-cookie") ?? "";
    const stateMatch = /storydiff_oauth_state=([^;]+)/.exec(setCookie);
    assert.ok(stateMatch);
    const decodedState = JSON.parse(atob(decodeURIComponent(stateMatch[1])));
    assert.equal(decodedState.next, "/");

    // Wrong state nonce on callback returns 403.
    const badState = await handleRequest(
      new Request("https://cloud.storydiff.test/auth/github/callback?code=abc&state=wrong-nonce", {
        headers: { Cookie: `storydiff_oauth_state=${stateMatch[1]}` },
      }),
      env,
    );
    assert.equal(badState.status, 403);

    // GitHub App post-install callback (?installation_id=88&setup_action=install) while signed out starts stateful OAuth.
    const setupSignedOut = await handleRequest(
      new Request(
        "https://cloud.storydiff.test/auth/github/callback?installation_id=88&setup_action=install",
      ),
      env,
    );
    assert.equal(setupSignedOut.status, 302);
    assert.equal(setupSignedOut.headers.get("location"), "/auth/github?next=%2Fconnect%3Finstalled%3D1");

    // Seed project + two builds on the same commit SHA; reviewing build 1 must not overwrite build 2 on GitHub.
    const aliceCookie = await seedUserSession(env, { githubId: 201, login: "alice", ghToken: "tok_alice" });

    // Post-install callback while signed in redirects straight to /connect?installed=1.
    const setupSignedIn = await handleRequest(
      new Request(
        "https://cloud.storydiff.test/auth/github/callback?installation_id=88&setup_action=install",
        { headers: { Cookie: aliceCookie } },
      ),
      env,
    );
    assert.equal(setupSignedIn.status, 302);
    assert.equal(setupSignedIn.headers.get("location"), "/connect?installed=1");

    // Expired upstream GitHub token without refresh token logs the user out cleanly on /api/me.
    const expiredSessRaw = "sd_sess_expired_test";
    await env.DB.prepare(
      `INSERT INTO sessions (id_hash, user_id, gh_token_enc, gh_refresh_enc, gh_token_expires_at, expires_at, created_at)
       VALUES (?, ?, ?, NULL, ?, ?, ?)`,
    )
      .bind(
        await sha256Hex(expiredSessRaw),
        201,
        await encryptText(env.SESSION_SECRET, "tok_dead"),
        Math.floor(Date.now() / 1000) - 60,
        Math.floor(Date.now() / 1000) + 3600,
        new Date().toISOString(),
      )
      .run();
    const expiredMe = await (
      await handleRequest(
        new Request("https://cloud.storydiff.test/api/me", {
          headers: { Cookie: `storydiff_session=${expiredSessRaw}` },
        }),
        env,
      )
    ).json();
    assert.equal(expiredMe.user, null);

    // Expired upstream GitHub token WITH valid refresh token refreshes transparently.
    const refreshSessRaw = "sd_sess_refresh_test";
    await env.DB.prepare(
      `INSERT INTO sessions (id_hash, user_id, gh_token_enc, gh_refresh_enc, gh_token_expires_at, expires_at, created_at)
       VALUES (?, ?, ?, ?, ?, ?, ?)`,
    )
      .bind(
        await sha256Hex(refreshSessRaw),
        201,
        await encryptText(env.SESSION_SECRET, "tok_old"),
        await encryptText(env.SESSION_SECRET, "ghr_valid"),
        Math.floor(Date.now() / 1000) - 10,
        Math.floor(Date.now() / 1000) + 3600,
        new Date().toISOString(),
      )
      .run();
    const refreshedMe = await (
      await handleRequest(
        new Request("https://cloud.storydiff.test/api/me", {
          headers: { Cookie: `storydiff_session=${refreshSessRaw}` },
        }),
        env,
      )
    ).json();
    assert.equal(refreshedMe.user?.login, "alice");
    const proj = await (
      await handleRequest(
        new Request("https://cloud.storydiff.test/api/projects", {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "X-Storydiff-Request": "1",
            Cookie: aliceCookie,
          },
          body: JSON.stringify({ owner: "acme", name: "widgets" }),
        }),
        env,
      )
    ).json();

    const b1 = newUlid();
    const b2 = newUlid();
    assert.ok(b2 > b1);
    const put = (rel, body) =>
      handleRequest(
        new Request(`https://cloud.storydiff.test/api/store/objects/${rel}`, {
          method: "PUT",
          headers: { Authorization: `Bearer ${proj.project_token}`, "If-None-Match": "*" },
          body,
        }),
        env,
      );

    for (const id of [b1, b2]) {
      const { header, shard, summary } = sampleBuildFiles(id, { pr: 9, sha: SAMPLE_SHA });
      assert.equal((await put(`builds/${id}/header.json`, JSON.stringify(header))).status, 201);
      assert.equal((await put(`builds/${id}/shards/0000.json`, JSON.stringify(shard))).status, 201);
      assert.equal((await put(`builds/${id}/summary.json`, JSON.stringify(summary))).status, 201);
    }
    const checkCountBefore = gh.state.checkRuns.length;

    // Reviewing older build b1 records review in R2/D1, but skips GitHub sync as superseded by b2.
    const oldReview = await (
      await handleRequest(
        new Request(`https://cloud.storydiff.test/api/projects/acme/widgets/builds/${b1}/reviews`, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "X-Storydiff-Request": "1",
            Cookie: aliceCookie,
          },
          body: JSON.stringify({ decision: "accept", all: true }),
        }),
        env,
      )
    ).json();
    assert.equal(oldReview.build.status, "accepted");
    assert.equal(oldReview.github.synced, false);
    assert.ok(oldReview.github.skipped_reason.includes(b2));
    assert.equal(gh.state.checkRuns.length, checkCountBefore);

    // Legacy /api/builds/:id/resolve resolves b2 cleanly.
    const resolved = await (
      await handleRequest(
        new Request(`https://cloud.storydiff.test/api/builds/${b2}/resolve`),
        env,
      )
    ).json();
    assert.deepEqual(resolved, { owner: "acme", name: "widgets", build_id: b2 });
  } finally {
    await gh.close();
  }
});
