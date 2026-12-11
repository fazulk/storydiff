# storydiff

storydiff is a visual regression engine for Storybook. It opens each story in headless Chromium, takes a PNG, and compares it pixel by pixel with the accepted baseline. It records every build, diff, and review in an append-only store on disk or in S3.

storydiff needs no Storybook addon. It talks to the runtime that every Storybook renderer shares: `index.json`, `iframe.html`, and the preview channel. React, Vue, Solid, Svelte, Lit, Angular, and HTML stories all go through the same code path. The test suite runs it against React, Vue 3, and Solid Storybooks built with Storybook 11.

## Install

Build the CLI from source with Rust 1.85 or newer:

```sh
cargo install --path crates/storydiff-cli
storydiff browser path
```

`storydiff browser path` prints the Chromium it will use. It looks at `--chrome`, then `STORYDIFF_CHROME`, then the Playwright cache, the macOS app folders, and `PATH`.

## Quick start

Build your Storybook, then capture it:

```sh
npx storybook build --output-dir storybook-static
storydiff run --storybook storybook-static
```

The first run has no baseline, so every snapshot is new. Accept them to make the first baseline:

```sh
storydiff review accept --build latest --all
```

Change a component, build again, and run again. storydiff prints each changed snapshot with its pixel count and exits 1 while changes wait for review.

| Command | What it does |
| --- | --- |
| `storydiff run --storybook <dir or url>` | Capture, compare, and record a build. |
| `storydiff review accept --build <id> --all` | Accept every change in a build. `reject` and `reset` work the same way. Use `--key story@mode@chromium` for one snapshot. |
| `storydiff show [build]` | Print a build's status, counts, and changed rows. |
| `storydiff diff base.png head.png --overlay out.png` | Compare two PNG files. |
| `storydiff stories --storybook <dir or url>` | List the stories a run would capture. |
| `storydiff fsck` | Check every document and image in the store. |
| `storydiff bench` | Time the pixel diff on synthetic images. |

Most commands take `--json`. Logs go to stderr and results go to stdout.

| Exit code | Meaning |
| --- | --- |
| 0 | Passed, or every change accepted. |
| 1 | Changes are pending or rejected. |
| 2 | A story failed to render. |
| 3 | Usage or configuration error. |
| 4 | Infrastructure error, such as a missing browser or an unreachable store. |

Pass `--exit-zero-on-changes` to `run` to exit 0 when the only problem is pending changes.

### Baselines

`--baseline auto` is the default. It walks up to 200 commits of first-parent history and picks the newest complete build recorded on one of them. If none matches, it picks the newest build on the current branch. `--baseline branch:main` picks the newest build on a branch. `--baseline build:<id>` pins one build.

### Sharding

Split a large Storybook across machines that share one store:

```sh
id=$(storydiff build create --storybook storybook-static --shards 2)
storydiff run --storybook storybook-static --build "$id" --shard 0/2
storydiff run --storybook storybook-static --build "$id" --shard 1/2
storydiff finalize "$id"
```

## Review UI and reports

`storydiff serve` starts the review UI and HTTP API on `http://127.0.0.1:7700`. It shows each change side by side, as a swipe, as an onion skin, and as a diff overlay. Accept and reject buttons write review events to the store.

```sh
storydiff serve --open
storydiff serve --host 0.0.0.0 --read-only
```

A server bound to anything but loopback can be reached from the network. Pass `--read-only` or `--api-token` there.

`storydiff report` writes a static HTML report that opens from `file://`. It holds the build's images and the commands to accept it.

```sh
storydiff report latest --out storydiff-report
```

For a multi-repo hosted SaaS with GitHub OAuth sign-in, 1-click repository onboarding, native yellow `in_progress` GitHub App Check Runs, and a Solid 2.0 review studio running all-in-one on Cloudflare (Workers + D1 + R2), see [apps/cloud/README.md](apps/cloud/README.md). For a lightweight single-repo Cloudflare Worker without D1, see [workers/review/README.md](workers/review/README.md).

## Remote stores

Any command that takes `--store` also takes an S3 URI. storydiff signs requests with `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, and `AWS_SESSION_TOKEN`.

```sh
export AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=...
storydiff run --storybook storybook-static --store s3://my-bucket/storydiff
```

For MinIO or Cloudflare R2, pass the endpoint:

```sh
storydiff run --storybook storybook-static \
  --store s3://storydiff/main \
  --s3-endpoint https://<account>.r2.cloudflarestorage.com \
  --s3-region auto
```

`--store`, `--s3-endpoint`, and `--s3-region` also read `STORYDIFF_STORE`, `STORYDIFF_S3_ENDPOINT`, and `STORYDIFF_S3_REGION`. The store is append-only, so parallel CI jobs can write to one bucket without locks.

## GitHub Actions

The action at the root of this repository builds storydiff, captures your Storybook, uploads the HTML report as an artifact, writes the job summary, and keeps one comment up to date on the pull request.

```yaml
name: visual
on:
  push:
    branches: [main]
  pull_request:

permissions:
  contents: read
  pull-requests: write

concurrency:
  group: storydiff-${{ github.ref }}

jobs:
  storydiff:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0
      - uses: actions/setup-node@v4
        with:
          node-version: 22
      - run: npm ci
      - uses: fazulk/storydiff@v0.3.0
        with:
          storybook-build-cmd: npm run build-storybook
```

On pushes to the default branch the action accepts every change, so that build becomes the baseline for later pull requests. Set `accept-on-default-branch: "false"` to review those by hand.

The local `.storydiff` store is saved with `actions/cache`. A pull request restores the newest store from its base branch. With a shallow checkout, the action can't walk commit history, so it compares against the latest build of the base branch. Use `fetch-depth: 0` to match baselines by commit. The cached store grows with every build, and GitHub evicts old cache entries once a repository passes its cache limit. For long-lived history, or a store shared across runners and branches, use `store: s3://bucket/prefix` and pass AWS credentials as environment variables.

| Input | Default | Purpose |
| --- | --- | --- |
| `storybook-dir` | `storybook-static` | Static Storybook to capture. |
| `storybook-url` | | Running Storybook to capture instead. |
| `storybook-build-cmd` | | Command run before capture. |
| `store` | `.storydiff` | Store directory, `s3://` URI, or `https://.../api/store` URL. |
| `project-token` | | Storydiff Cloud project token (`sd_proj_...`). Targets `<cloud-url>/api/store`, exits 0 on pending PR changes while the GitHub App Check Run stays yellow, and skips local caching. |
| `cloud-url` | | Storydiff Cloud base URL used with `project-token`. |
| `baseline` | `auto` | Baseline selector. |
| `only`, `skip` | | Story globs, one per line. |
| `viewport` | `1200x900@1` | Default viewport. |
| `threshold` | `0.063` | Per-pixel color distance threshold. |
| `exit-zero-on-changes` | `false` | Pass the job when changes only wait for review. |
| `comment-on-pr` | `true` | Keep one storydiff comment on the pull request. Needs `pull-requests: write`. |
| `create-check-run` | `false` | Add a storydiff check run. Needs `checks: write`. |
| `commit-status` | `false` | Post a GitHub Commit Status (`pending` while unreviewed, `success` when accepted/passed, `failure` when rejected/errored). Needs `statuses: write`. |
| `report-url-base` | | Hosted review dashboard URL (e.g. a Cloudflare Worker). Links checks and PR comments to `#build=<id>`. |
| `upload-report` | `true` | Upload the HTML report artifact. |
| `cache-store` | `true` | Cache a local store with `actions/cache`. |
| `storydiff-bin` | | Use a prebuilt binary instead of building one. |

The action also has `s3-endpoint`, `s3-region`, `concurrency`, `nav`, `report-artifact-name`, `accept-on-default-branch`, `chrome-path`, and `github-token` inputs. Its outputs are `build-id`, `status`, `exit-code`, `changed-count`, `new-count`, `errored-count`, and `report-dir`. The job exits with the `storydiff run` exit code.

Pull requests from forks get a read-only token and no repository secrets. With a local cached store, the action still runs the diff, writes the job summary, and logs a warning instead of commenting. When using `store: s3://...`, fork workflows without S3 credentials cannot open the bucket; either fall back to a local store on fork PRs or expose read-only credentials separately.

Two runs on the same pull request at once can both create a comment. The `concurrency` group in the example prevents that.

### Reporting from your own workflow

`storydiff ci github` does the reporting on its own. It reads `GITHUB_TOKEN`, `GITHUB_REPOSITORY`, `GITHUB_SHA`, and `GITHUB_API_URL`.

```sh
storydiff ci github latest \
  --summary-file "$GITHUB_STEP_SUMMARY" \
  --post-comment --pr 42 \
  --check-run \
  --report-url "$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID"
```

It finds its earlier comment by the `<!-- storydiff:pr-comment -->` marker and edits it. The check run concludes `success` for passed or accepted builds and `failure` otherwise. The command exits 0 when reporting works, whatever the build status.

## Docker

The image installs Debian bookworm's Chromium package and a fixed font set. To guarantee byte-identical pixels across rebuilds and runners, build the image once for one architecture, push it to a registry, and pin it by digest (`image@sha256:...`) in CI.

```sh
docker build -t storydiff .
docker run --rm -v "$PWD:/work" --user "$(id -u):$(id -g)" storydiff run --storybook storybook-static
```

The image runs as the non-root user `storydiff` with `/work` as its working directory. Pass `--user` with your own uid so the container can write `.storydiff` into the mounted directory. Inside a container storydiff passes `--no-sandbox` to Chromium. On Linux it always passes `--disable-dev-shm-usage`. Set `STORYDIFF_NO_SANDBOX=1` to drop the sandbox outside Docker, for example on a CI runner without user namespaces.

## Storybook parameters

storydiff reads `parameters.chromatic` first, then `parameters.storydiff`, which wins on conflicts. Chromatic parameters work without edits.

| Parameter | Chromatic | storydiff | Effect |
| --- | --- | --- | --- |
| `disableSnapshot` | yes | yes | Skip the story. `disable` works too. |
| `delay` | yes | yes | Wait this many milliseconds before capture. |
| `diffThreshold` | yes | yes | Per-pixel color distance threshold, 0 to 1. |
| `diffIncludeAntiAliasing` | yes | yes | Count anti-aliased pixels as changes. |
| `pauseAnimationAtEnd` | yes | yes | Finish animations instead of pausing them at the start. |
| `viewports` | yes | yes | Capture once per width. |
| `modes` | yes | yes | Capture once per mode, with its `viewport`, `globals`, and `disable`. |
| `cropToViewport` | yes | yes | Capture the viewport instead of the full page. |
| `forcedColors` | yes | yes | Emulate `forced-colors: active`. |
| `prefersReducedMotion` | yes | yes | Emulate `prefers-reduced-motion: reduce`. |
| `media` | yes | yes | Emulate `print` media. |
| `ignoreSelectors` | yes | yes | Mask matching elements from the diff. |
| `isolate` | no | yes | Always capture in a fresh browser context. |
| `timeout` | no | yes | Per-story capture timeout in milliseconds. |
| `maxDiffPixels` | no | yes | Changed pixels tolerated before a snapshot counts as changed. |
| `waitForAriaBusy` | no | yes | Wait until no element has `aria-busy="true"`. |

Elements with `data-chromatic="ignore"`, `.chromatic-ignore`, or `data-storydiff="ignore"` are masked from the diff. `data-visual-test="transparent"`, `"removed"`, and `"blackout"` hide, remove, or black out an element before capture. Stories tagged `!storydiff`, `!chromatic`, or `!snapshot` are never captured.

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
./fixtures/storybooks/build-all.sh
cargo test --workspace
```

`build-all.sh` builds the React, Vue 3, and Solid fixture Storybooks. The end-to-end tests capture them in a real Chromium. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) describes the capture pipeline, the diff engine, and the store layout.
