# storydiff Cloudflare Worker dashboard

Hosted visual review dashboard running on Cloudflare Workers with a native R2 binding (`env.BUCKET`). No S3 credentials or external database are needed on the server.

## Deploy

1. Edit `wrangler.toml` so `bucket_name` and `STORE_PREFIX` match your R2 bucket and prefix.
2. Install dev dependencies and set secrets:

```sh
cd workers/review
npm install
npx wrangler secret put REVIEW_API_TOKEN
npx wrangler secret put GITHUB_TOKEN
```

- `REVIEW_API_TOKEN`: bearer token entered once in the dashboard login modal (writes fail closed if unset).
- `GITHUB_TOKEN`: fine-grained GitHub PAT with `Commit statuses: write` and `Pull requests: write` on your repository so Accept and Reject flip the PR status from yellow `pending` to green `success` or red `failure` and update the sticky PR comment.

3. Deploy:

```sh
npm run deploy
```

4. Point your GitHub Actions workflow at the Worker URL:

```yaml
- uses: fazulk/storydiff@v0.2.0
  env:
    AWS_ACCESS_KEY_ID: ${{ secrets.AWS_ACCESS_KEY_ID }}
    AWS_SECRET_ACCESS_KEY: ${{ secrets.AWS_SECRET_ACCESS_KEY }}
  with:
    storybook-build-cmd: npm run build-storybook
    store: s3://storydiff-demo/ci
    s3-endpoint: https://<account-id>.r2.cloudflarestorage.com
    s3-region: auto
    exit-zero-on-changes: "true"
    commit-status: "true"
    comment-on-pr: "true"
    report-url-base: https://storydiff-review.<subdomain>.workers.dev
```
