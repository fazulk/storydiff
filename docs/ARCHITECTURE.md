# storydiff architecture and Phase 1 specification

An open-source visual regression testing engine for Storybook. It captures stories from any frontend framework (Solid, React, Vue, Svelte, Lit, Angular, HTML), compares each snapshot pixel by pixel against an accepted baseline, and writes immutable build, diff, and review records that a web UI and GitHub Actions consume without schema changes.

- **Phase 1.** Core capture engine, fast pixel diff engine, append-only object store, and runnable CLI and library entrypoint that executes on any machine.
- **Phase 2.** Review web UI and HTTP API layered directly over the Phase 1 store and diff crate for visual inspection and approvals.
- **Phase 3.** GitHub Actions workflow, S3-compatible remote storage backend, PR check runs, and container image with pinned browser and fonts.

## Arena synthesis note

Three independent architecture candidates ran in parallel before coding, then a cross-vendor judge scored them on five criteria (bottleneck rigor, Storybook compatibility, Phase 1 to 3 continuity, diff engine design, and minimalism).

- **Selected base.** Candidate 1 (scored 24 of 25 by cross-judge on Claude Opus 5.5). It grounded bottleneck claims in direct host measurements against a real Storybook 11 static build and headless Chromium, caught real runtime edge cases (`storyUnchanged` on re-selection, global state leaking across hot navigations, `optimizeForSpeed` overhead on smaller frames), and designed a clean six-crate workspace with an append-only sharded store.
- **Grafts pulled from Candidate 2.** Deterministic diff cache under `diffs/<base_pixel>-<head_pixel>-<cfg_hash>/` storing `result.json`, a 2-bit indexed `mask.png`, and `overlay.png`; connected 32x32 tile `regions` (capped at 64) alongside `bbox`; pinning `ReviewTarget` to `head: PixelHash`; `index/prs/<n>/<build_id>` day-one markers; `schema: u32` on every JSON file; `unhandledErrorsWhilePlaying` and `storyFinished { status: "error" }` failure checks; tab recycling every N stories; `parameters.storydiff.isolate`; and SIGKILL crash-safety plus `fsck` verification.
- **Grafts pulled from Candidate 3.** Open Shadow DOM traversal for image decoding and ignore selectors; `document.getAnimations({ subtree: true })`; excluding WebSocket, EventSource, `data:`, and HMR URLs from network-idle tracking.
- **Grafts pulled from Argos (`@argos-ci/storybook`).** Stabilization masking attributes `[data-visual-test="transparent"]`, `[data-visual-test="blackout"]`, and `[data-visual-test="removed"]` alongside `[data-chromatic="ignore"]`, `.chromatic-ignore`, and `[data-storydiff="ignore"]`, plus optional `waitForAriaBusy` settling and deterministic font rendering flags (`--disable-lcd-text`, `--font-render-hinting=none`).
- **Rejected designs.** SQLite or Postgres as the primary source of truth (write contention across parallel CI jobs and object storage; allowed only as a rebuildable cache in Phase 2), mutable baseline pointer files, Playwright Node sidecars for capture, mandatory Storybook plugins, and pure hot navigation without cold confirmation.

## 1. Language choice and measured bottlenecks

### Chosen language: Rust

Direct host probes on this machine (Apple M3 Pro, 12 cores, macOS arm64, Rust 1.99.0, `chrome-headless-shell` 159, Storybook 11.0.4 static build at 1200x900) measured where wall time goes:

| Step | Measured cost | Limiting resource |
|---|---|---|
| Hot navigation to `storyRendered` | 103 to 106 ms | Idle wall time (100 ms Storybook animation timer) |
| Cold navigation with warm HTTP cache | 128 to 133 ms | Browser parse and render |
| `Page.captureScreenshot` PNG (1200x900) | 34.5 ms median (6.8 KB) | Chromium PNG encoder and WebSocket IPC |
| `Page.captureScreenshot` with `optimizeForSpeed` (1200x900) | 37.6 ms median (21.4 KB) | Larger base64 payload outweighs encoder savings on small frames |
| `Page.captureScreenshot` PNG (1200x2432) | 66.6 ms default, 50.1 ms with `optimizeForSpeed` | Chromium PNG encoder |
| BLAKE3 of PNG file (6.8 KB) | 0.005 ms | CPU |
| Rust PNG decode to RGBA (1200x900) | 3.7 ms | CPU |
| BLAKE3 of raw RGBA (4.3 MB) | 2.2 ms | CPU |
| Row-skipping diff at 1% changed | 0.13 ms | Memory bandwidth |
| Full YIQ diff plus overlay at 100% changed | 2.6 ms | CPU |
| Overlay PNG encode (fast level) | 0.78 ms | CPU |

Two findings dictate the architecture:

1. **Browser rendering dominates fresh captures.** Because Storybook's animation wait is mostly idle time, tab concurrency scales nearly linearly (measured 6.1 snapshots/s at 1 tab up to 65.9 snapshots/s at 12 tabs in one browser).
2. **Rust controls CPU diffing, memory bounds, deployment, and reuse.** At 65.9 snapshots/s, worst-case decode plus diff plus overlay uses under one CPU core, with zero garbage-collector pauses on large RGBA buffers. Rust builds one static binary with no Node or Python runtime required at capture time, links the same diff crate into the Phase 2 HTTP server, and compiles the same diff crate to WebAssembly for interactive threshold tuning in the Phase 2 web UI.

Go is the main runner-up for deployment and concurrency, but loses on PNG decode speed, SIMD control, GC pressure on multi-megabyte image buffers, and browser WASM reuse. Zig 0.17 lacks mature HTTP, WebSocket, PNG, and S3 libraries. Bun and Python need native addons for fast pixel loops and heavier runtime packaging.

## 2. Framework-agnostic Storybook compatibility

### Zero mandatory plugin

Every Storybook framework renderer (Solid, React, Vue 3, Svelte, Lit, Angular, Preact, HTML) compiles to the same runtime contract:

1. `/index.json` (Storybook 7 through 11, schema v4 or v5), with `/stories.json` fallback (Storybook 6.4 to 6.5, schema v3).
2. `/iframe.html`, which mounts any framework into `#storybook-root` (or `#root` on Storybook 6).
3. `window.__STORYBOOK_PREVIEW__`, `window.__STORYBOOK_ADDONS_CHANNEL__`, and `window.__STORYBOOK_MODULE_CORE_EVENTS__`.

Targeting this browser contract directly requires zero edits to `.storybook/main.ts` and zero per-framework code.

### Inputs

- **Static directory (`--storybook ./storybook-static`, canonical).** Served by an embedded loopback HTTP server on `127.0.0.1:0`. Immutable, deterministic, offline-capable, no HMR noise.
- **Running URL (`--storybook http://localhost:6006`).** Uses the same browser code path without the embedded server. Listens for `storyIndexInvalidated` and aborts cleanly if HMR mutates the index mid-run.

### Discovery and parameter resolution

1. Fetch `/index.json` (fall back to `/stories.json` on 404). Keep entries with `type == "story"` (and `subtype == "story"` when present). Drop `docs` entries and entries excluded by tags (`!storydiff`, `!chromatic`, `!snapshot`) or `--only` / `--skip` globs.
2. Sort stories by `import_path` and then `story_id` so contiguous slices assigned to worker tabs hit warm ES module caches.
3. Read merged project, component, and story parameters inside the worker tab via `await window.__STORYBOOK_PREVIEW__.loadStory({ storyId })`. Serialize only `chromatic`, `storydiff`, `viewport`, and `layout` keys with a function-stripping replacer.

### Hybrid navigation policy

Hot navigation is fast, but Storybook globals (`theme`, `locale`) and global styles persist across `setCurrentStory` calls. The engine enforces one invariant: **hot captures can only prove sameness**.

1. Each worker tab runs in its own isolated CDP `BrowserContext` and boots `/iframe.html` once.
2. For each snapshot with an existing baseline, the worker captures via hot navigation:
   - Reset storage, scroll position, active focus, and args (`resetStoryArgs`).
   - Always send the complete globals map via `updateGlobals` over the channel when globals differ. Globals never ride in the URL, because Storybook drops URL global values outside `[a-zA-Z0-9 _-]` (so `fr-FR.UTF-8` would silently vanish).
   - Emit `setCurrentStory` for a new story, or `forceRemount` when re-selecting the already active story (avoids the `storyUnchanged` hang observed on Storybook 11). `updateGlobals` and `resetStoryArgs` only rerender and skip `play()`, so the final render is always one of these two, and `play()` runs against the final globals.
   - If the hot capture matches the baseline by file hash or pixel hash, emit `Unchanged` immediately and store nothing.
   - A `storyIndexInvalidated` event (HMR or a rebuilt Storybook under the server) aborts the whole run instead of failing one story.
3. Whenever a hot capture is anything but an exact match, including a difference within `--threshold` or inside ignore regions, or when no baseline exists (`New`), or when `parameters.storydiff.isolate == true`, or when `--nav cold` is set, the worker captures cold in a fresh browser context. The verdict comes from the cold capture; the hot comparison is reused only when the cold pixels and ignore regions are identical to the hot ones.
   - If the cold capture disagrees with the hot capture, flag `hot_mismatch = true` to surface leaky stories.
   - Repeat cold capture up to 3 attempts until two consecutive pixel hashes match (if they never converge, record the final capture with `unstable = true`).
4. Recycle hot worker tabs every `recycle_every` stories (default 50) and immediately after any render error or crash.

The residual assumption in `hybrid`: a hot capture that exactly matches its baseline is trusted, even though state leaked from an earlier story could in principle reproduce the baseline by coincidence while a cold render would not. `--nav cold` removes that assumption by capturing every snapshot in its own browser context, at the cost of a cold boot per snapshot.

### Deterministic settling pipeline

Chromium launches with `--hide-scrollbars`, `--force-color-profile=srgb`, `--font-render-hinting=none`, `--disable-lcd-text`, `--disable-background-timer-throttling`, `--disable-renderer-backgrounding`, `--mute-audio`, `--no-first-run`, and `--disable-extensions`.

All Storybook runtime code lives in one embedded `agent.js` injected via `Page.addScriptToEvaluateOnNewDocument`. For each capture:

1. **Render and `play()`.** Wait for `storyFinished` (checking `status !== "error"`) when available, else `storyRendered`. Fail fast on `storyThrewException`, `storyErrored`, `storyMissing`, `playFunctionThrewException`, `unhandledErrorsWhilePlaying`, or uncaught `Runtime.exceptionThrown`.
2. **Fonts.** `await document.fonts.ready`.
3. **Images and media.** Traverse document and open shadow roots for `<img>` elements, force `loading = "eager"`, wait for `complete` and `decode().catch(() => {})`. Pause `<video>` at `currentTime = 0`.
4. **Optional `aria-busy`.** When `waitForAriaBusy` is enabled, wait until no `[aria-busy="true"]` element remains.
5. **Network quiet.** Track active HTTP/Fetch/XHR requests on the Rust side via CDP `Network` events, ignoring `WebSocket`, `EventSource`, `data:`, and Vite/Webpack HMR URLs. Wait for zero active requests for `network_idle_ms` (default 50 ms).
6. **Animations and carets.** Inject deterministic stylesheet hiding carets (`caret-color: transparent !important`), disabling smooth scroll (`scroll-behavior: auto !important`), and stabilizing transitions. Apply Argos masking attributes (`[data-visual-test="transparent"]` -> `visibility: hidden`, `[data-visual-test="removed"]` -> `display: none`, `[data-visual-test="blackout"]` -> solid mask). Collect `document.getAnimations({ subtree: true })`; finish finite animations when `pauseAnimationAtEnd` is true (default), or pause at `currentTime = 0` for infinite animations and when `pauseAnimationAtEnd` is false.
7. **Delay and paint flush.** Sleep `delay` ms if configured, then await two `requestAnimationFrame` ticks.
8. **Ignore rects and capture.** Collect bounding rects (including open shadow roots) for `[data-chromatic="ignore"]`, `.chromatic-ignore`, `[data-storydiff="ignore"]`, and `ignoreSelectors`. Capture lossless PNG via `Page.captureScreenshot` (full document height capped at 16,384 px unless `cropToViewport` is true).

### Chromatic and Argos parameter compatibility

Effective config merges `defaults -> project config -> parameters.chromatic -> parameters.storydiff`. Supported keys include `disableSnapshot` (`disable`), `delay`, `diffThreshold`, `diffIncludeAntiAliasing`, `pauseAnimationAtEnd`, `viewports`, `modes` (with `viewport`, `globals`, `disable`), `cropToViewport`, `forcedColors`, `prefersReducedMotion`, `media`, `ignoreSelectors`, plus `parameters.storydiff` keys (`isolate`, `timeout`, `maxDiffPixels`, `waitForAriaBusy`).

## 3. Workspace layout and core domain types

Seven crates with strictly downward dependencies:

```
storydiff-cli ──► storydiff-server ──► storydiff-engine ──► { storydiff-capture, storydiff-store, storydiff-image } ──► storydiff-core
```

- `crates/storydiff-core`. Branded IDs (`Digest`, `BlobId`, `PixelHash`, `StoryId`, `ModeName`, `BuildId`, `EventId`, `SnapshotKey`), config structs, data-carrying `Verdict` enum, `BuildHeader`, `ShardResult`, `BuildSummary`, pinned `ReviewEvent`, pure `effective_baseline` and `build_status` fold functions. Zero I/O, zero async.
- `crates/storydiff-image`. Fast PNG decode and encode, `blob_id`, `pixel_hash`, tiered YIQ diff with lazy Vysniauskas 3x3 anti-aliasing detection, 32x32 connected-component `regions`, 2-bit indexed `mask.png`, and `overlay.png`. Pure CPU, wasm32-compatible.
- `crates/storydiff-store`. Create-only `ObjectStore` trait, atomic local `FsObjectStore`, content-addressed blobs, deterministic diff cache, sharded build read/write, append-only review events, derived baselines, git ancestry helper, and `fsck` integrity checker.
- `crates/storydiff-capture`. Embedded static HTTP server, Storybook index discovery, Chrome/headless-shell discovery and launch, typed raw CDP client over `tokio-tungstenite`, embedded `agent.js`, and isolated worker tab pool.
- `crates/storydiff-engine`. Library entrypoint orchestrating discovery, baseline resolution, bounded capture-to-rayon diff pipeline, hybrid cold confirmation, and store persistence.
- `crates/storydiff-server`. Phase 2 review server: an axum JSON API over the store, an embedded zero-build visual diff UI (side by side, swipe, diff overlay, onion skin), and a static HTML report exporter. Every response folds decisions with `effective_decision` and `build_status`, and every review goes through `storydiff_engine::append_review`, so the store stays the only source of truth.
- `crates/storydiff-cli`. Thin CLI wrapper (`run`, `diff`, `stories`, `review`, `show`, `build create`, `finalize`, `browser`, `fsck`, `bench`, `serve`, `report`, `ci github`) with JSON stdout, stderr logs, and stable exit codes.

## 4. Fast pixel comparison engine

The comparison cascade executes cheapest checks first:

0. **Tier 0 (`FileHash`).** `blob_id(head_png) == baseline.blob`. Zero decoding, zero allocation.
1. **Tier 1 (`PixelHash`).** Decode head PNG, compute `blake3("sdpx1" || width_le || height_le || rgba8)`. If equal to `baseline.pixels`, skip fetching and decoding the baseline blob.
2. **Diff cache.** Check `diffs/<base_pixel>-<head_pixel>-<cfg_hash>/result.json`. Reuse cached stats, mask, and overlay when present.
3. **Tier 2 (Row-skipping YIQ plus lazy AA).** Align images top-left on `max_w x max_h` without resampling. Skip identical rows via slice equality (`memcmp`), skip identical pixels as `u32`, skip pixels inside ignore rects, evaluate Kotsarenko and Ramos YIQ delta (`0.5053*dY^2 + 0.299*dI^2 + 0.1957*dQ^2 > 35215 * t^2`, default `t = 0.063`), and run Vysniauskas 3x3 anti-aliasing detection only on over-threshold pixels when `include_aa == false`. Pixels outside the overlap on dimension changes always count as changed (`size_changed = true`).
4. **Tier 3 (Artifacts).** Only when `Changed`, produce a 2-bit indexed `mask.png` (0 same, 1 changed, 2 AA, 3 out of bounds), an `overlay.png` (faded baseline luminance with `#FF0050` changed, `#FFC400` AA, `#2979FF` overflow, `#B0B0B0` ignored), `bbox`, and up to 64 connected dirty `regions` on a 32x32 tile grid.

Parallelism runs one snapshot per `rayon` worker fed by a bounded channel (`2 * concurrency`) from the `tokio` capture tabs.

## 5. Append-only storage layout (Phase 1 to Phase 3)

Every write uses create-only `ObjectStore::put_new` (temp file plus atomic hard-link on disk; conditional PUT on S3 in Phase 3). No object is ever overwritten and no lock is required.

```
<store-root>/
  store.json                                      {"schema": 1, "format": 1}
  blobs/<aa>/<blake3-hex>.png                     Captured PNGs and overlays
  diffs/<base_px>-<head_px>-<cfg_hash>/
    result.json                                   DiffStats + DiffOptions
    mask.png                                      2-bit indexed PNG for Phase 2 UI canvas
    overlay.png                                   Human-viewable diff PNG
  builds/<build_id>/
    header.json                                   BuildHeader (written once)
    shards/<i>-of-<n>.json                        ShardResult (written once per shard)
    summary.json                                  Deterministic BuildSummary
  reviews/<build_id>/<event_id>.json              Append-only ReviewEvent pinned to PixelHash
  index/commits/<sha>/<build_id>                  Empty marker
  index/branches/<branch-b64url>/<build_id>       Empty marker
  index/prs/<pr_number>/<build_id>                Empty marker (ready for Phase 3)
```

Baselines are derived from one selected baseline build's rows and its review events via `effective_baseline`: accepted `Changed` and `New` rows advance the baseline to `row.head` with the head's `ignore_rects`, while unaccepted rows carry `row.baseline` forward untouched with `row.baseline_ignore_rects`, the ignore regions captured alongside that baseline image. Ignore regions always travel with the image they were measured on, so a filtered or skipped row does not lose its masks.

The build header pins what every shard must agree on:

- `storybook.story_list_hash` is a blake3 hash of the selected story ids in order. A shard whose Storybook lists different stories is refused with exit code 3 before it captures anything, so one build never mixes two Storybook builds.
- `baseline_reviews` lists the review events that were folded into the baseline when the build was created. Shards resolve the baseline with exactly those events, so a review appended while shards are running cannot change the baseline halfway through a build.
- `finalize` refuses a build in which two shards captured the same snapshot key. Phase 2's web server reads this store directly, appends review events, and may maintain a rebuildable SQLite search cache. Phase 3's GitHub Action runs sharded builds against an S3 backend and updates check runs from `build_status`.

## 6. Phase 1 runnable commands and exit codes

- `storydiff run` — discover, capture, compare, persist, and print summary (supports `--storybook`, `--store`, `--baseline`, `--branch`, `--commit`, `--pr`, `--accept`, `--only`, `--skip`, `--viewport`, `--concurrency`, `--nav`, `--threshold`, `--build`, `--shard`, `--json`).
- `storydiff diff <base.png> <head.png>` — standalone fast pixel comparison writing optional `--overlay`, `--mask`, and `--json`.
- `storydiff stories --storybook <dir|url>` — discover and list Storybook stories from `index.json` or `stories.json`.
- `storydiff review <accept|reject|reset> --build <id>` — append a pinned `ReviewEvent`. `--all` is refused on an incomplete sharded build, because it would cover shards nobody has seen yet; pass explicit `--key` targets or finalize first.
- `storydiff show <build_id>` — print full build summary, derived status, and snapshot rows.
- `storydiff build create` and `storydiff finalize` — sharded build lifecycle.
- `storydiff browser path` — locate installed headless Chromium or Chrome and print version metadata.
- `storydiff fsck` — verify store integrity (every manifest, shard, and referenced blob).
- `storydiff bench` — deterministic pixel diff benchmark on synthetic and real pairs.
- `storydiff serve` — review UI and HTTP API on `127.0.0.1:7700` (`--host`, `--port`, `--read-only`, `--api-token` or `STORYDIFF_API_TOKEN`, `--reviewer`, `--open`). Review writes need the `X-Storydiff-Request: 1` header and a same-origin caller, and a loopback server refuses requests that name a non-loopback host.
- `storydiff report [BUILD]` — write a self-contained, read-only HTML report (`--out`, default `storydiff-report`) that opens from `file://` and shows the CLI commands to approve it.
- `storydiff ci github [BUILD]` — render the build as Markdown (`--summary-file` appends it to `$GITHUB_STEP_SUMMARY`), upsert one sticky PR comment marked `<!-- storydiff:pr-comment -->` (`--post-comment`), and create a completed check run (`--check-run`, `success` only for passed or accepted builds). It exits 0 whenever reporting succeeds, 3 on missing `--repo`, `--pr`, `--sha`, or token, and 4 when the GitHub API fails.

On Linux, Chromium always gets `--disable-dev-shm-usage`. Inside Docker (`/.dockerenv`) or with `STORYDIFF_NO_SANDBOX=1`, it also gets `--no-sandbox` and `--disable-setuid-sandbox`.

Exit codes: `0` passed or accepted, `1` changes pending or rejected, `2` one or more stories errored, `3` usage or configuration error, `4` infrastructure error.
