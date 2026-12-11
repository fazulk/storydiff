# Storydiff Cloud

Multi-repo visual regression platform running all-in-one on Cloudflare (**Workers + D1 + R2**) with a **Solid 2.0** review studio and native **GitHub App** integration.

## What it provides

- **One-click GitHub OAuth sign-in**: verifies live repository permissions on GitHub (`pull` to view private repos, `push`/`maintain`/`admin` to approve or reject visual diffs).
- **Native GitHub App Check Runs**: posts a yellow `in_progress` Check Run when visual changes wait for review, then updates the Check Run to green `success` or red `failure` and refreshes the sticky PR comment the moment a reviewer clicks Accept, Reject, or Reset.
- **Tenant-isolated HTTP ObjectStore (`/api/store/*`)**: CI runs authenticate with a single per-project `STORYDIFF_PROJECT_TOKEN` (`sd_proj_...`), storing builds under `projects/<project_id>/` in R2 with zero AWS credentials in repository secrets.
- **Solid 2.0 visual review studio**: Side by side, Swipe, Diff overlay/mask with clickable changed regions, Onion/Blink, synced zoom/pan, review history drawer, and keyboard shortcuts (`j`/`k`, `1`-`4`, `a`/`r`/`u`, `/`, `?`).

## Local development

```sh
cd apps/cloud
npm install
npm run typecheck
npm run build
npm test
```

## Deploy to Cloudflare

1. Create the D1 database and set `database_id` in [wrangler.toml](wrangler.toml):
   ```sh
   npx wrangler d1 create storydiff-cloud
   npm run db:migrate:remote
   ```
2. Create a GitHub App with:
   - **Callback URL**: `https://<your-worker-url>/auth/github/callback`
   - **Setup URL** (redirect on update): `https://<your-worker-url>/auth/github/callback`
   - **Webhook URL**: `https://<your-worker-url>/api/webhooks/github`
   - **Permissions**: Checks (Read and write), Pull requests (Read and write), Metadata (Read-only)
   - **Events**: Installation, Installation repositories
   - Leave **Request user authorization (OAuth) during installation** unchecked (Storydiff starts its own CSRF-protected OAuth sign-in flow when the setup redirect arrives without a session).
3. Set Worker secrets:
   ```sh
   npx wrangler secret put GITHUB_APP_ID
   npx wrangler secret put GITHUB_APP_CLIENT_ID
   npx wrangler secret put GITHUB_APP_CLIENT_SECRET
   npx wrangler secret put GITHUB_APP_PRIVATE_KEY
   npx wrangler secret put GITHUB_WEBHOOK_SECRET
   npx wrangler secret put SESSION_SECRET
   ```
4. Deploy:
   ```sh
   npm run deploy
   ```
