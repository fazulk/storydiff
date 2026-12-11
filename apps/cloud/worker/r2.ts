import { SCHEMA_VERSION, buildStatus } from "./fold.ts";
import type {
  BuildHeader,
  BuildSummary,
  Decision,
  LoadedBuild,
  ReviewEvent,
  Reviewer,
  ReviewScope,
  ShardResult,
  SnapshotResult,
} from "./types.ts";
import { isValidDigest, isValidUlid, newUlid } from "./ulid.ts";

export class HttpError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

export function normalizePrefix(raw: string): string {
  const trimmed = raw.trim().replace(/^\/+|\/+$/g, "");
  return trimmed ? `${trimmed}/` : "";
}

export function validateObjectKey(key: string): void {
  if (!key) throw new HttpError(400, "empty object key");
  const segments = key.split("/");
  for (let i = 0; i < segments.length; i++) {
    const seg = segments[i]!;
    if (!seg || seg === "." || seg === ".." || (i === 0 && seg === ".tmp") || /[\0\\]/.test(seg)) {
      throw new HttpError(400, `invalid object key ${JSON.stringify(key)}`);
    }
  }
}

export class ProjectR2Store {
  private readonly bucket: R2Bucket;
  private readonly prefix: string;

  constructor(bucket: R2Bucket, storagePrefix: string) {
    this.bucket = bucket;
    this.prefix = normalizePrefix(storagePrefix);
  }

  private fullKey(rel: string): string {
    return `${this.prefix}${rel}`;
  }

  async getObject(relKey: string): Promise<R2ObjectBody | null> {
    validateObjectKey(relKey);
    return this.bucket.get(this.fullKey(relKey));
  }

  async headObject(relKey: string): Promise<R2Object | null> {
    validateObjectKey(relKey);
    return this.bucket.head(this.fullKey(relKey));
  }

  async putObjectNew(
    relKey: string,
    body: ArrayBuffer | Uint8Array | string,
    contentType?: string,
  ): Promise<"created" | "exists"> {
    validateObjectKey(relKey);
    const written = await this.bucket.put(this.fullKey(relKey), body, {
      onlyIf: { etagDoesNotMatch: "*" },
      httpMetadata: contentType ? { contentType } : undefined,
    });
    return written === null ? "exists" : "created";
  }

  async listObjectsPage(
    relPrefix: string,
    cursor?: string,
  ): Promise<{ keys: string[]; next_cursor: string | null }> {
    const clean = relPrefix.replace(/^\/+/, "");
    if (clean) validateObjectKey(clean.replace(/\/+$/, ""));
    const page = await this.bucket.list({
      prefix: this.fullKey(clean),
      cursor: cursor || undefined,
      limit: 500,
    });
    const keys: string[] = [];
    for (const obj of page.objects) {
      if (obj.key.startsWith(this.prefix)) {
        keys.push(obj.key.slice(this.prefix.length));
      }
    }
    return {
      keys,
      next_cursor: page.truncated && page.cursor ? page.cursor : null,
    };
  }

  private async listAllKeys(relPrefix: string): Promise<string[]> {
    const keys: string[] = [];
    let cursor: string | undefined;
    for (;;) {
      const page = await this.bucket.list({ prefix: this.fullKey(relPrefix), cursor });
      for (const obj of page.objects) {
        if (obj.key.startsWith(this.prefix)) {
          keys.push(obj.key.slice(this.prefix.length));
        }
      }
      if (!page.truncated || !page.cursor) break;
      cursor = page.cursor;
    }
    keys.sort();
    return keys;
  }

  private async getJson<T>(relKey: string): Promise<T | null> {
    const obj = await this.bucket.get(this.fullKey(relKey));
    if (!obj) return null;
    try {
      return (await obj.json()) as T;
    } catch (err) {
      throw new HttpError(500, `corrupt JSON at ${relKey}: ${String(err)}`);
    }
  }

  async listBuildIds(): Promise<string[]> {
    const fullPrefix = this.fullKey("builds/");
    const ids = new Set<string>();
    let cursor: string | undefined;
    for (;;) {
      const page = await this.bucket.list({
        prefix: fullPrefix,
        delimiter: "/",
        cursor,
      });
      for (const dir of page.delimitedPrefixes ?? []) {
        if (!dir.startsWith(fullPrefix)) continue;
        const id = dir.slice(fullPrefix.length).replace(/\/$/, "");
        if (isValidUlid(id)) ids.add(id);
      }
      for (const obj of page.objects) {
        if (!obj.key.startsWith(fullPrefix) || !obj.key.endsWith("/header.json")) continue;
        const id = obj.key.slice(fullPrefix.length, -"/header.json".length);
        if (isValidUlid(id)) ids.add(id);
      }
      if (!page.truncated || !page.cursor) break;
      cursor = page.cursor;
    }
    return [...ids].sort();
  }

  async loadBuild(buildId: string): Promise<LoadedBuild | null> {
    if (!isValidUlid(buildId)) {
      throw new HttpError(400, `invalid build id ${JSON.stringify(buildId)}`);
    }
    const header = await this.getJson<BuildHeader>(`builds/${buildId}/header.json`);
    if (!header) return null;
    const summary = await this.getJson<BuildSummary>(`builds/${buildId}/summary.json`);

    const [shardKeys, reviewKeys] = await Promise.all([
      this.listAllKeys(`builds/${buildId}/shards/`),
      this.listAllKeys(`reviews/${buildId}/`),
    ]);

    const shardResults = await Promise.all(
      shardKeys.filter((k) => k.endsWith(".json")).map((k) => this.getJson<ShardResult>(k)),
    );
    const byIndex = new Map<number, ShardResult>();
    for (const shard of shardResults) {
      if (
        shard !== null &&
        shard.build === buildId &&
        shard.count === header.shard_count &&
        Number.isInteger(shard.index) &&
        shard.index >= 0 &&
        shard.index < header.shard_count &&
        !byIndex.has(shard.index)
      ) {
        byIndex.set(shard.index, shard);
      }
    }
    const shards = [...byIndex.entries()]
      .sort((a, b) => a[0] - b[0])
      .map(([, s]) => s);

    if (summary && shards.length !== header.shard_count) {
      throw new HttpError(500, `build ${buildId} is missing shard files`);
    }

    const reviewResults = await Promise.all(
      reviewKeys.filter((k) => k.endsWith(".json")).map((k) => this.getJson<ReviewEvent>(k)),
    );
    const reviews = reviewResults
      .filter((r): r is ReviewEvent => r !== null && r.build === buildId)
      .sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));

    const rows: SnapshotResult[] = [];
    for (const shard of shards) rows.push(...shard.rows);
    rows.sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));

    const status = buildStatus(summary, rows, reviews, header.accept_policy);
    return { header, shards, rows, summary, reviews, status };
  }

  async appendReview(
    buildId: string,
    decision: Decision,
    keys: readonly string[] | null,
    reviewer: Reviewer,
    comment: string | null,
  ): Promise<{ event: ReviewEvent; build: LoadedBuild }> {
    const build = await this.loadBuild(buildId);
    if (!build) throw new HttpError(404, `build ${buildId} not found`);

    let scope: ReviewScope;
    if (keys === null) {
      if (!build.summary) {
        throw new HttpError(
          400,
          "cannot review all on an incomplete build; finalize it first or pass explicit keys",
        );
      }
      scope = { kind: "all" };
    } else {
      if (keys.length === 0) throw new HttpError(400, "no snapshot keys to review");
      const byKey = new Map<string, SnapshotResult>();
      for (const row of build.rows) byKey.set(row.key, row);
      const targets = keys.map((key) => {
        const row = byKey.get(key);
        if (!row) throw new HttpError(400, `build ${buildId} has no snapshot ${key}`);
        return { key: row.key, head: row.head?.pixels ?? null };
      });
      scope = { kind: "targets", targets };
    }

    let event: ReviewEvent | null = null;
    for (let attempt = 0; attempt < 4; attempt++) {
      const candidate: ReviewEvent = {
        schema: SCHEMA_VERSION,
        id: newUlid(),
        build: buildId,
        decision,
        scope,
        reviewer,
        at: new Date().toISOString(),
        comment,
      };
      const outcome = await this.putObjectNew(
        `reviews/${buildId}/${candidate.id}.json`,
        JSON.stringify(candidate),
        "application/json",
      );
      if (outcome === "created") {
        event = candidate;
        break;
      }
    }
    if (!event) throw new HttpError(500, "could not allocate unique review event id");

    const reloaded = await this.loadBuild(buildId);
    if (!reloaded) throw new HttpError(404, `build ${buildId} not found after review`);
    return { event, build: reloaded };
  }

  async getBlob(blobId: string): Promise<R2ObjectBody | null> {
    if (!isValidDigest(blobId)) {
      throw new HttpError(400, `invalid blob id ${JSON.stringify(blobId)}`);
    }
    return this.bucket.get(this.fullKey(`blobs/${blobId.slice(0, 2)}/${blobId}.png`));
  }
}
