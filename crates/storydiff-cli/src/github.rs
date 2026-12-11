use std::fmt::{self, Write as _};
use std::str::FromStr;
use std::time::Duration;

use reqwest::Method;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use storydiff_core::{
    BuildStatus, BuildSummary, EffectiveDecision, SnapshotResult, Verdict, effective_decision,
};
use storydiff_store::{LoadedBuild, error_chain};
use url::Url;

const STICKY_MARKER: &str = "<!-- storydiff:pr-comment -->";
const MAX_TABLE_ROWS: usize = 50;
const MAX_CELL_CHARS: usize = 300;
/// GitHub refuses comment bodies and check run summaries longer than about 65,535 characters.
const GITHUB_BODY_LIMIT_BYTES: usize = 65_000;
const COMMENT_PAGE_SIZE: usize = 100;
const MAX_COMMENT_PAGES: u32 = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    owner: String,
    name: String,
}

impl FromStr for Repo {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let is_safe_path_segment = |part: &str| {
            !part.is_empty()
                && part != "."
                && !part.contains("..")
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        match s.split_once('/') {
            Some((owner, name)) if is_safe_path_segment(owner) && is_safe_path_segment(name) => {
                Ok(Self {
                    owner: owner.to_owned(),
                    name: name.to_owned(),
                })
            }
            _ => Err(format!("expected a repository as owner/name, got {s:?}")),
        }
    }
}

impl fmt::Display for Repo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

fn check_conclusion(status: BuildStatus) -> &'static str {
    match status {
        BuildStatus::Passed | BuildStatus::Accepted => "success",
        BuildStatus::Pending
        | BuildStatus::Rejected
        | BuildStatus::Failed
        | BuildStatus::Incomplete => "failure",
    }
}

struct Reviewed<'a> {
    row: &'a SnapshotResult,
    decision: EffectiveDecision,
}

fn reportable_rows(build: &LoadedBuild) -> Vec<Reviewed<'_>> {
    build
        .rows
        .iter()
        .filter(|row| row.verdict.needs_review() || matches!(row.verdict, Verdict::Errored(_)))
        .map(|row| Reviewed {
            row,
            decision: effective_decision(row, &build.reviews, build.header.accept_policy),
        })
        .collect()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn headline(build: &LoadedBuild, rows: &[Reviewed<'_>], summary: &BuildSummary) -> String {
    let counts = &summary.counts;
    let missing = &summary.missing_shards;
    let decided = |d: EffectiveDecision| rows.iter().filter(|r| r.decision == d).count();
    let reviewable = rows.iter().filter(|r| r.row.verdict.needs_review()).count();
    match build.status {
        BuildStatus::Passed => format!(
            "No visual changes in {}",
            plural(counts.total as usize, "snapshot", "snapshots")
        ),
        BuildStatus::Accepted => format!("{} accepted", plural(reviewable, "change", "changes")),
        BuildStatus::Pending => format!(
            "{} of {} need review",
            decided(EffectiveDecision::Pending),
            plural(reviewable, "change", "changes")
        ),
        BuildStatus::Rejected => format!(
            "{} rejected",
            plural(decided(EffectiveDecision::Rejected), "change", "changes")
        ),
        BuildStatus::Failed => format!(
            "{} errored",
            plural(counts.errored as usize, "snapshot", "snapshots")
        ),
        BuildStatus::Incomplete if missing.is_empty() => {
            "Every shard has run, waiting for finalize".into()
        }
        BuildStatus::Incomplete => format!(
            "Waiting for {} {}",
            if missing.len() == 1 {
                "shard"
            } else {
                "shards"
            },
            missing
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn check_title(build: &LoadedBuild) -> String {
    format!(
        "storydiff {}: {}",
        build.status.as_str(),
        headline(build, &reportable_rows(build), &build.summary_or_computed())
    )
}

fn inline_code(value: &str) -> String {
    format!("`{}`", value.replace('`', "'"))
}

fn escape_table_cell(value: &str) -> String {
    let mut out = String::new();
    for (i, c) in value.chars().enumerate() {
        if i == MAX_CELL_CHARS {
            out.push_str("...");
            break;
        }
        match c {
            '\\' | '|' | '[' | ']' | '*' | '_' | '`' => {
                out.push('\\');
                out.push(c);
            }
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' | '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@' | b'/'))
    {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn verdict_cell(verdict: &Verdict) -> String {
    match verdict {
        Verdict::Changed(stats) => {
            let mut text = format!(
                "changed, {} px ({:.3}%)",
                stats.diff_pixels,
                stats.diff_ratio * 100.0
            );
            if let Some(d) = stats.dimension_change {
                let _ = write!(
                    text,
                    ", {}x{} -> {}x{}",
                    d.base_width, d.base_height, d.head_width, d.head_height
                );
            }
            text
        }
        Verdict::New => "new".into(),
        Verdict::Removed => "removed".into(),
        Verdict::Errored(err) => format!(
            "errored in {}: {}",
            err.phase.as_str(),
            escape_table_cell(&err.message)
        ),
        Verdict::Unchanged { .. } => "unchanged".into(),
        Verdict::Skipped { .. } => "skipped".into(),
    }
}

fn decision_cell(decision: EffectiveDecision) -> &'static str {
    match decision {
        EffectiveDecision::NotRequired => "",
        EffectiveDecision::Pending => "pending",
        EffectiveDecision::Accepted => "accepted",
        EffectiveDecision::Rejected => "rejected",
    }
}

fn flags_cell(row: &SnapshotResult) -> String {
    crate::row_flags(row).collect::<Vec<_>>().join(", ")
}

fn format_duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} s", ms as f64 / 1000.0)
    }
}

pub fn render_pr_markdown(build: &LoadedBuild, report_url: Option<&str>) -> String {
    let h = &build.header;
    let summary = build.summary_or_computed();
    let c = &summary.counts;
    let rows = reportable_rows(build);
    let mut md = String::new();
    let _ = writeln!(md, "{STICKY_MARKER}");
    let _ = writeln!(md, "## storydiff: {}\n", build.status.as_str());
    let _ = writeln!(md, "**{}.**\n", headline(build, &rows, &summary));

    let mut meta = format!("Build {}", inline_code(&h.id.to_string()));
    if let Some(branch) = &h.git.branch {
        let _ = write!(meta, " on {}", inline_code(branch));
    }
    if let Some(commit) = &h.git.commit {
        let short: String = commit.chars().take(7).collect();
        let _ = write!(meta, " at {}", inline_code(&short));
    }
    match h.baseline {
        Some(baseline) => {
            let _ = write!(
                meta,
                ", compared with baseline {}",
                inline_code(&baseline.to_string())
            );
        }
        None => meta.push_str(", with no baseline"),
    }
    if let Some(done) = &build.summary {
        let _ = write!(meta, ", took {}", format_duration(done.duration_ms));
    }
    let _ = writeln!(md, "{meta}.\n");
    if summary.env_mismatch {
        let _ = writeln!(
            md,
            "The baseline was captured in a different environment, so some changes may come from fonts or the browser.\n"
        );
    }

    let _ = writeln!(
        md,
        "| Total | Unchanged | Changed | New | Removed | Errored | Skipped |\n\
         |---:|---:|---:|---:|---:|---:|---:|\n\
         | {} | {} | {} | {} | {} | {} | {} |\n",
        c.total, c.unchanged, c.changed, c.new, c.removed, c.errored, c.skipped
    );

    if !rows.is_empty() {
        let _ = writeln!(
            md,
            "| Story | Mode | Verdict | Review | Flags |\n|---|---|---|---|---|"
        );
        for r in rows.iter().take(MAX_TABLE_ROWS) {
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} | {} |",
                inline_code(&escape_table_cell(r.row.key.story_id.as_str())),
                escape_table_cell(r.row.key.mode.as_str()),
                verdict_cell(&r.row.verdict),
                decision_cell(r.decision),
                flags_cell(r.row)
            );
        }
        if rows.len() > MAX_TABLE_ROWS {
            let _ = writeln!(md, "\n... and {} more", rows.len() - MAX_TABLE_ROWS);
        }
        md.push('\n');
    }

    if let Some(url) = report_url {
        let _ = writeln!(md, "[Open the storydiff report](<{url}>)\n");
    }

    let open = rows.iter().find(|r| {
        matches!(
            r.decision,
            EffectiveDecision::Pending | EffectiveDecision::Rejected
        )
    });
    if let Some(first) = open {
        if build.summary.is_some() {
            let _ = writeln!(
                md,
                "Accept every change:\n\n```sh\nstorydiff review accept --build {} --all\n```",
                h.id
            );
        } else {
            let _ = writeln!(
                md,
                "The build is not finalized, so accept snapshots one key at a time, \
                 or run `storydiff finalize {}` once every shard has run:\n\n\
                 ```sh\nstorydiff review accept --build {} --key {}\n```",
                h.id,
                h.id,
                shell_quote(&first.row.key.to_string())
            );
        }
    }
    md
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

const GITHUB_STATUS_DESCRIPTION_LIMIT_CHARS: usize = 140;

fn truncate_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

pub fn commit_status_state(status: BuildStatus) -> &'static str {
    match status {
        BuildStatus::Passed | BuildStatus::Accepted => "success",
        BuildStatus::Pending | BuildStatus::Incomplete => "pending",
        BuildStatus::Rejected | BuildStatus::Failed => "failure",
    }
}

pub fn commit_status_body(context: &str, build: &LoadedBuild, target_url: Option<&str>) -> Value {
    let title = check_title(build);
    let mut body = json!({
        "state": commit_status_state(build.status),
        "context": context,
        "description": truncate_chars(&title, GITHUB_STATUS_DESCRIPTION_LIMIT_CHARS),
    });
    if let Some(url) = target_url {
        body["target_url"] = json!(url);
    }
    body
}

pub fn check_run_body(
    name: &str,
    head_sha: &str,
    build: &LoadedBuild,
    markdown: &str,
    details_url: Option<&str>,
) -> Value {
    let mut body = json!({
        "name": name,
        "head_sha": head_sha,
        "status": "completed",
        "conclusion": check_conclusion(build.status),
        "output": {
            "title": check_title(build),
            "summary": truncate_utf8(markdown, GITHUB_BODY_LIMIT_BYTES),
        },
    });
    if let Some(url) = details_url {
        body["details_url"] = json!(url);
    }
    body
}

#[derive(Debug)]
pub struct GithubError(String);

impl fmt::Display for GithubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub struct GithubClient {
    http: reqwest::Client,
    api: String,
    repo: Repo,
    token: String,
}

impl GithubClient {
    pub fn new(api_base: &Url, repo: Repo, token: String) -> Result<Self, GithubError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("storydiff/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| GithubError(format!("cannot build the HTTP client: {e}")))?;
        Ok(Self {
            http,
            api: api_base.as_str().trim_end_matches('/').to_owned(),
            repo,
            token,
        })
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T, GithubError> {
        let mut request = self
            .http
            .request(method.clone(), format!("{}{path}", self.api))
            .bearer_auth(&self.token)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(body) = body {
            request = request.json(body);
        }
        let failed = |message: String| GithubError(format!("GitHub API {method} {path} {message}"));
        let response = request
            .send()
            .await
            .map_err(|e| failed(format!("failed: {}", error_chain(&e))))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| text.chars().take(200).collect());
            let hint = if status == reqwest::StatusCode::FORBIDDEN {
                " (comments need `pull-requests: write` and check runs need `checks: write`; \
                 pull requests from forks get a read-only token)"
            } else {
                ""
            };
            return Err(failed(format!("returned {status}: {detail}{hint}")));
        }
        response
            .json()
            .await
            .map_err(|e| failed(format!("returned an unexpected body: {}", error_chain(&e))))
    }

    async fn send_for_id(
        &self,
        method: Method,
        path: &str,
        body: &Value,
    ) -> Result<u64, GithubError> {
        let created: Created = self.send(method, path, Some(body)).await?;
        Ok(created.id)
    }

    async fn viewer_login(&self) -> Option<String> {
        let user: CommentUser = self.send(Method::GET, "/user", None).await.ok()?;
        (!user.login.is_empty()).then_some(user.login)
    }

    async fn find_sticky_comment(&self, pr: u32) -> Result<Option<u64>, GithubError> {
        let viewer = self.viewer_login().await;
        for page in 1..=MAX_COMMENT_PAGES {
            let path = format!(
                "/repos/{}/issues/{pr}/comments?per_page={COMMENT_PAGE_SIZE}&page={page}",
                self.repo
            );
            let comments: Vec<Comment> = self.send(Method::GET, &path, None).await?;
            let sticky = comments.iter().find(|c| {
                let has_marker = c
                    .body
                    .as_deref()
                    .is_some_and(|b| b.trim_start().starts_with(STICKY_MARKER));
                if !has_marker {
                    return false;
                }
                match (&viewer, &c.user) {
                    (Some(me), Some(author)) => author.login == *me,
                    (None, Some(author)) => {
                        author.kind.eq_ignore_ascii_case("Bot") || author.login.ends_with("[bot]")
                    }
                    _ => false,
                }
            });
            if let Some(comment) = sticky {
                return Ok(Some(comment.id));
            }
            if comments.len() < COMMENT_PAGE_SIZE {
                break;
            }
        }
        Ok(None)
    }

    pub async fn upsert_pr_comment(&self, pr: u32, body: &str) -> Result<u64, GithubError> {
        let payload = json!({ "body": truncate_utf8(body, GITHUB_BODY_LIMIT_BYTES) });
        let (method, path) = match self.find_sticky_comment(pr).await? {
            Some(id) => (
                Method::PATCH,
                format!("/repos/{}/issues/comments/{id}", self.repo),
            ),
            None => (
                Method::POST,
                format!("/repos/{}/issues/{pr}/comments", self.repo),
            ),
        };
        self.send_for_id(method, &path, &payload).await
    }

    pub async fn create_check_run(&self, body: &Value) -> Result<u64, GithubError> {
        let path = format!("/repos/{}/check-runs", self.repo);
        self.send_for_id(Method::POST, &path, body).await
    }

    pub async fn create_commit_status(&self, sha: &str, body: &Value) -> Result<u64, GithubError> {
        let path = format!("/repos/{}/statuses/{sha}", self.repo);
        self.send_for_id(Method::POST, &path, body).await
    }
}

#[derive(Deserialize)]
struct Created {
    id: u64,
}

#[derive(Deserialize)]
struct CommentUser {
    #[serde(default)]
    login: String,
    #[serde(default, rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Comment {
    id: u64,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    user: Option<CommentUser>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repos_must_be_owner_slash_name() {
        let repo: Repo = "storydiff/storydiff.rs".parse().unwrap();
        assert_eq!(repo.to_string(), "storydiff/storydiff.rs");
        assert!("my-org_1/repo-2".parse::<Repo>().is_ok());
        for bad in [
            "",
            "owner",
            "/repo",
            "owner/",
            "a/b/c",
            "../repo",
            "./repo",
            "owner/..",
            "owner/.",
            "o/a..b",
            "own er/repo",
            "owner/repo?x",
            "owner/répo",
        ] {
            assert!(bad.parse::<Repo>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cells_cannot_break_out_of_a_table_row() {
        assert_eq!(escape_table_cell("a|b\nc\r\nd<b>"), "a\\|b c  d&lt;b&gt;");
        let long = "x".repeat(MAX_CELL_CHARS + 10);
        assert_eq!(escape_table_cell(&long).len(), MAX_CELL_CHARS + 3);
    }

    #[test]
    fn truncation_keeps_whole_characters() {
        assert_eq!(truncate_utf8("héllo", 2), "h");
        assert_eq!(truncate_utf8("héllo", 3), "hé");
        assert_eq!(truncate_utf8("hi", 10), "hi");
    }

    #[test]
    fn conclusions_fail_on_anything_but_passed_or_accepted() {
        use BuildStatus::*;
        for (status, want) in [
            (Passed, "success"),
            (Accepted, "success"),
            (Pending, "failure"),
            (Rejected, "failure"),
            (Failed, "failure"),
            (Incomplete, "failure"),
        ] {
            assert_eq!(check_conclusion(status), want, "{status:?}");
        }
    }
}
