import assert from "node:assert/strict";
import test from "node:test";

import { handleRequest } from "../src/index.ts";
import { STICKY_MARKER } from "../src/github.ts";
import { isValidUlid, newUlid } from "../src/ulid.ts";

const BUILD_ID = "01JZZZZZZZZZZZZZZZZZZZZZZ1";
const COMMIT_SHA = "4ee6c3e7d5d2940bd4e74ad5805edd57a9fabcdb";
const BLOB_BASE = "1".repeat(64);
const BLOB_HEAD = "2".repeat(64);
const BLOB_MASK = "3".repeat(64);
const BLOB_OVERLAY = "4".repeat(64);
const PIXEL_BASE = "a".repeat(64);
const PIXEL_HEAD = "b".repeat(64);
const REVIEW_TOKEN = "secret-review-token-123";
const GH_TOKEN = "ghp_test_token_456";

function createMemoryR2(initial = {}) {
  const objects = new Map();
  for (const [key, value] of Object.entries(initial)) {
    const bytes = typeof value === "string" ? new TextEncoder().encode(value) : value;
    objects.set(key, { bytes, etag: `"etag-${objects.size + 1}"` });
  }
  return {
    objects,
    async get(key) {
      const entry = objects.get(key);
      if (!entry) return null;
      return {
        key,
        etag: entry.etag,
        body: new Blob([entry.bytes]).stream(),
        async json() {
          return JSON.parse(new TextDecoder().decode(entry.bytes));
        },
        async text() {
          return new TextDecoder().decode(entry.bytes);
        },
      };
    },
    async put(key, value, opts) {
      if (opts?.onlyIf?.etagDoesNotMatch === "*" && objects.has(key)) {
        return null;
      }
      const bytes =
        typeof value === "string" ? new TextEncoder().encode(value) : new Uint8Array(value);
      const etag = `"etag-${objects.size + 1}"`;
      objects.set(key, { bytes, etag });
      return { key, etag };
    },
    async list({ prefix = "", delimiter } = {}) {
      const matched = [...objects.keys()].filter((k) => k.startsWith(prefix)).sort();
      if (!delimiter) {
        return {
          objects: matched.map((key) => ({ key })),
          delimitedPrefixes: [],
          truncated: false,
        };
      }
      const direct = [];
      const prefixes = new Set();
      for (const key of matched) {
        const rest = key.slice(prefix.length);
        const idx = rest.indexOf(delimiter);
        if (idx === -1) direct.push({ key });
        else prefixes.add(prefix + rest.slice(0, idx + delimiter.length));
      }
      return {
        objects: direct,
        delimitedPrefixes: [...prefixes].sort(),
        truncated: false,
      };
    },
  };
}

function seedPendingBucket() {
  const header = {
    schema: 1,
    id: BUILD_ID,
    created_at: "2026-12-11T03:00:00Z",
    git: {
      commit: "20703d2000000000000000000000000000000000",
      branch: "demo/recolor-primary-button",
      pr: 1,
      repo: "fazulk/storydiff-demo",
      pr_head_sha: COMMIT_SHA,
    },
    storybook: { source: "storybook-static", index_version: 5, story_count: 2 },
    env: {
      os: "linux",
      arch: "x86_64",
      browser: "chromium",
      browser_version: "136.0",
      storydiff_version: "0.2.0",
    },
    baseline: null,
    shard_count: 1,
    accept_policy: {
      auto_accept_changed: false,
      auto_accept_new: false,
      auto_accept_removed: false,
    },
  };
  const shard = {
    schema: 1,
    build: BUILD_ID,
    index: 0,
    count: 1,
    rows: [
      {
        key: "components-button--primary@default@chromium",
        title: "Components/Button",
        name: "Primary",
        import_path: "./src/Button.stories.jsx",
        verdict: {
          kind: "changed",
          diff_pixels: 5101,
          aa_pixels: 0,
          sub_threshold_pixels: 0,
          ignored_pixels: 0,
          overflow_pixels: 0,
          total_pixels: 1080000,
          diff_ratio: 5101 / 1080000,
          max_delta: 0.5,
          size_changed: false,
          overlay: BLOB_OVERLAY,
          mask: BLOB_MASK,
        },
        baseline: { blob: BLOB_BASE, pixels: PIXEL_BASE, width: 1200, height: 900, bytes: 10 },
        head: { blob: BLOB_HEAD, pixels: PIXEL_HEAD, width: 1200, height: 900, bytes: 10 },
        ignore_rects: [],
        hot_mismatch: false,
        unstable: false,
        truncated: false,
        capture_ms: 420,
      },
      {
        key: "components-button--secondary@default@chromium",
        title: "Components/Button",
        name: "Secondary",
        import_path: "./src/Button.stories.jsx",
        verdict: { kind: "unchanged", tier: "file_hash" },
        baseline: { blob: BLOB_BASE, pixels: PIXEL_BASE, width: 1200, height: 900, bytes: 10 },
        head: { blob: BLOB_BASE, pixels: PIXEL_BASE, width: 1200, height: 900, bytes: 10 },
        ignore_rects: [],
        hot_mismatch: false,
        unstable: false,
        truncated: false,
        capture_ms: 120,
      },
    ],
  };
  const summary = {
    schema: 1,
    build: BUILD_ID,
    shard_count: 1,
    missing_shards: [],
    counts: {
      total: 2,
      unchanged: 1,
      changed: 1,
      new: 0,
      removed: 0,
      errored: 0,
      skipped: 0,
      hot_mismatch: 0,
      unstable: 0,
    },
    env_mismatch: false,
    duration_ms: 1500,
  };
  return createMemoryR2({
    [`ci/builds/${BUILD_ID}/header.json`]: JSON.stringify(header),
    [`ci/builds/${BUILD_ID}/summary.json`]: JSON.stringify(summary),
    [`ci/builds/${BUILD_ID}/shards/0-of-1.json`]: JSON.stringify(shard),
    [`ci/blobs/${BLOB_HEAD.slice(0, 2)}/${BLOB_HEAD}.png`]: new Uint8Array([0x89, 0x50, 0x4e, 0x47]),
  });
}

test("ULID generator produces valid 26-char Crockford ULIDs", () => {
  const id = newUlid();
  assert.equal(id.length, 26);
  assert.equal(isValidUlid(id), true);
  assert.equal(isValidUlid("not-a-ulid"), false);
});

test("GET /api/builds, /api/builds/:id, and /api/blobs/:id serve R2 builds with security headers", async () => {
  const bucket = seedPendingBucket();
  const env = {
    BUCKET: bucket,
    STORE_PREFIX: "ci",
    REVIEW_API_TOKEN: REVIEW_TOKEN,
    GITHUB_TOKEN: GH_TOKEN,
  };

  const healthRes = await handleRequest(new Request("https://review.example.workers.dev/api/health"), env);
  assert.equal(healthRes.status, 200);
  assert.equal(healthRes.headers.get("x-frame-options"), "DENY");
  assert.equal(healthRes.headers.get("x-content-type-options"), "nosniff");
  const health = await healthRes.json();
  assert.equal(health.ok, true);
  assert.equal(health.read_only, false);
  assert.equal(health.auth_required, true);
  assert.equal(health.github_sync_enabled, true);

  const listRes = await handleRequest(new Request("https://review.example.workers.dev/api/builds"), env);
  assert.equal(listRes.status, 200);
  const list = await listRes.json();
  assert.equal(list.builds.length, 1);
  assert.equal(list.builds[0].id, BUILD_ID);
  assert.equal(list.builds[0].status, "pending");

  const detailRes = await handleRequest(
    new Request(`https://review.example.workers.dev/api/builds/${BUILD_ID}`),
    env,
  );
  assert.equal(detailRes.status, 200);
  const detail = await detailRes.json();
  assert.equal(detail.status, "pending");
  assert.equal(detail.rows.length, 2);
  assert.equal(detail.rows[0].decision, "pending");
  assert.equal(detail.rows[0].urls.head, `/api/blobs/${BLOB_HEAD}`);

  const blobRes = await handleRequest(
    new Request(`https://review.example.workers.dev/api/blobs/${BLOB_HEAD}`),
    env,
  );
  assert.equal(blobRes.status, 200);
  assert.equal(blobRes.headers.get("content-type"), "image/png");
  assert.equal(blobRes.headers.get("cache-control"), "public, max-age=31536000, immutable");
});

test("POST /api/builds/:id/reviews fails closed without token, enforces CSRF, writes R2 review, and flips GitHub status", async () => {
  const bucket = seedPendingBucket();
  const baseEnv = {
    BUCKET: bucket,
    STORE_PREFIX: "ci",
    REVIEW_API_TOKEN: REVIEW_TOKEN,
    GITHUB_TOKEN: GH_TOKEN,
    GITHUB_REPO: "fazulk/storydiff-demo",
    GITHUB_CHECK_CONTEXT: "storydiff",
  };

  // Fails closed if REVIEW_API_TOKEN is missing
  const noTokenRes = await handleRequest(
    new Request(`https://review.example.workers.dev/api/builds/${BUILD_ID}/reviews`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Storydiff-Request": "1",
      },
      body: JSON.stringify({ decision: "accept", all: true }),
    }),
    { BUCKET: bucket, STORE_PREFIX: "ci" },
  );
  assert.equal(noTokenRes.status, 403);

  // Rejects missing bearer token with 401 so UI opens its token prompt
  const unauthRes = await handleRequest(
    new Request(`https://review.example.workers.dev/api/builds/${BUILD_ID}/reviews`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Storydiff-Request": "1",
      },
      body: JSON.stringify({ decision: "accept", all: true }),
    }),
    baseEnv,
  );
  assert.equal(unauthRes.status, 401);

  // Rejects cross-origin
  const corsRes = await handleRequest(
    new Request(`https://review.example.workers.dev/api/builds/${BUILD_ID}/reviews`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Storydiff-Request": "1",
        Origin: "https://evil.example",
        Authorization: `Bearer ${REVIEW_TOKEN}`,
      },
      body: JSON.stringify({ decision: "accept", all: true }),
    }),
    baseEnv,
  );
  assert.equal(corsRes.status, 403);

  // Mock GitHub API for commit status + sticky comment PATCH
  const calls = [];
  const origFetch = globalThis.fetch;
  globalThis.fetch = async (url, init = {}) => {
    const u = String(url);
    const method = (init.method || "GET").toUpperCase();
    const body = init.body ? JSON.parse(String(init.body)) : null;
    calls.push({ method, url: u, body });

    if (u.endsWith("/user")) {
      return new Response(JSON.stringify({ login: "fazulk" }), { status: 200 });
    }
    if (u.includes(`/repos/fazulk/storydiff-demo/statuses/${COMMIT_SHA}`) && method === "POST") {
      return new Response(JSON.stringify({ id: 901 }), { status: 201 });
    }
    if (u.includes("/issues/1/comments?") && method === "GET") {
      return new Response(
        JSON.stringify([
          { id: 42, body: `${STICKY_MARKER}\nold`, user: { login: "github-actions[bot]", type: "Bot" } },
        ]),
        { status: 200 },
      );
    }
    if (u.endsWith("/issues/comments/42") && method === "PATCH") {
      return new Response(JSON.stringify({ id: 42 }), { status: 200 });
    }
    throw new Error(`unexpected fetch ${method} ${u}`);
  };

  try {
    // 1. Accept snapshot -> status flips to "success", sticky comment 42 patched
    const acceptRes = await handleRequest(
      new Request(`https://review.example.workers.dev/api/builds/${BUILD_ID}/reviews`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Storydiff-Request": "1",
          Origin: "https://review.example.workers.dev",
          Authorization: `Bearer ${REVIEW_TOKEN}`,
        },
        body: JSON.stringify({
          decision: "accept",
          keys: ["components-button--primary@default@chromium"],
          reviewer: "fazulk",
        }),
      }),
      baseEnv,
    );
    assert.equal(acceptRes.status, 201);
    const accepted = await acceptRes.json();
    assert.equal(accepted.build.status, "accepted");
    assert.equal(accepted.event.scope.kind, "targets");
    assert.equal(accepted.event.scope.targets[0].head, PIXEL_HEAD);
    assert.equal(accepted.github.synced, true);
    assert.equal(accepted.github.state, "success");
    assert.equal(accepted.github.status_id, 901);
    assert.equal(accepted.github.comment_id, 42);

    // Verify immutable review object persisted at storydiff's exact R2 path
    const reviewKey = `ci/reviews/${BUILD_ID}/${accepted.event.id}.json`;
    assert.equal(bucket.objects.has(reviewKey), true);

    const statusCall = calls.find((c) => c.url.includes("/statuses/"));
    assert.equal(statusCall.body.state, "success");
    assert.equal(statusCall.body.target_url, `https://review.example.workers.dev/#build=${BUILD_ID}`);
    const patchCall = calls.find((c) => c.method === "PATCH");
    assert.ok(patchCall.body.body.includes("## storydiff: accepted"));

    // 2. Reject snapshot -> status flips to "failure"
    calls.length = 0;
    const rejectRes = await handleRequest(
      new Request(`https://review.example.workers.dev/api/builds/${BUILD_ID}/reviews`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Storydiff-Request": "1",
          Authorization: `Bearer ${REVIEW_TOKEN}`,
        },
        body: JSON.stringify({
          decision: "reject",
          keys: ["components-button--primary@default@chromium"],
        }),
      }),
      baseEnv,
    );
    assert.equal(rejectRes.status, 201);
    const rejected = await rejectRes.json();
    assert.equal(rejected.build.status, "rejected");
    assert.equal(rejected.github.state, "failure");
  } finally {
    globalThis.fetch = origFetch;
  }
});

test("rejects unfinalized builds as incomplete, rejects lone surrogates, and enforces GITHUB_REPO allowlist", async () => {
  const bucket = seedPendingBucket();
  // Remove summary.json -> build is unfinalized and must stay incomplete even with all shards present
  bucket.objects.delete(`ci/builds/${BUILD_ID}/summary.json`);
  const env = {
    BUCKET: bucket,
    STORE_PREFIX: "ci",
    REVIEW_API_TOKEN: REVIEW_TOKEN,
    GITHUB_TOKEN: GH_TOKEN,
    GITHUB_REPO: "fazulk/other-repo",
  };

  const detailRes = await handleRequest(
    new Request(`https://review.example.workers.dev/api/builds/${BUILD_ID}`),
    env,
  );
  const detail = await detailRes.json();
  assert.equal(detail.complete, false);
  assert.equal(detail.status, "incomplete");

  // Lone UTF-16 surrogate in comment must be rejected with 400
  const badUtfRes = await handleRequest(
    new Request(`https://review.example.workers.dev/api/builds/${BUILD_ID}/reviews`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Storydiff-Request": "1",
        Authorization: `Bearer ${REVIEW_TOKEN}`,
      },
      body: `{"decision":"accept","keys":["components-button--primary@default@chromium"],"comment":"bad \\uD800 surrogate"}`,
    }),
    env,
  );
  assert.equal(badUtfRes.status, 400);

  // Build repo mismatch against GITHUB_REPO allowlist skips GitHub sync without making network calls
  const mismatchRes = await handleRequest(
    new Request(`https://review.example.workers.dev/api/builds/${BUILD_ID}/reviews`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Storydiff-Request": "1",
        Authorization: `Bearer ${REVIEW_TOKEN}`,
      },
      body: JSON.stringify({
        decision: "accept",
        keys: ["components-button--primary@default@chromium"],
      }),
    }),
    env,
  );
  assert.equal(mismatchRes.status, 201);
  const mismatch = await mismatchRes.json();
  assert.equal(mismatch.build.status, "incomplete");
  assert.equal(mismatch.github.synced, false);
  assert.ok(mismatch.github.skipped_reason.includes("does not match allowed GITHUB_REPO"));
});
