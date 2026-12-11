mod common;

use std::path::Path;

use common::{json, storydiff};
use std::process::Output;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use storydiff_core::{
    BlobId, BuildId, CaptureError, CapturePhase, DiffStats, Digest, DimensionChange, GitInfo,
    ImageRef, MatchTier, NavKind, PixelHash, SCHEMA_VERSION, ShardResult, SnapshotResult, Verdict,
};
use storydiff_store::Store;

const TOKEN: &str = "test-token-123";
const PR: u32 = 7;
const COMMENTS_PATH: &str = "/repos/o/r/issues/7/comments";
const COMMIT: &str = "abc1234def567800112233445566778899aabbcc";
const DURATION_MS: u64 = 1234;

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn image(tag: u8) -> ImageRef {
    ImageRef {
        blob: BlobId(Digest::from_bytes([tag; 32])),
        pixels: PixelHash(Digest::from_bytes([tag.wrapping_add(100); 32])),
        width: 64,
        height: 48,
        bytes: 100,
    }
}

fn row(story: &str, verdict: Verdict, baseline: Option<u8>, head: Option<u8>) -> SnapshotResult {
    SnapshotResult {
        key: format!("{story}@default@chromium").parse().unwrap(),
        title: "Example".into(),
        name: story.into(),
        import_path: "./x.stories.ts".into(),
        verdict,
        baseline: baseline.map(image),
        head: head.map(image),
        ignore_rects: Vec::new(),
        baseline_ignore_rects: Vec::new(),
        hot_mismatch: false,
        unstable: false,
        truncated: false,
        capture_ms: 1,
    }
}

fn changed_stats() -> DiffStats {
    DiffStats {
        diff_pixels: 256,
        aa_pixels: 0,
        sub_threshold_pixels: 0,
        ignored_pixels: 0,
        overflow_pixels: 64,
        total_pixels: 3072,
        diff_ratio: 256.0 / 3072.0,
        max_delta: 1.0,
        bbox: None,
        regions: Vec::new(),
        size_changed: true,
        dimension_change: Some(DimensionChange {
            base_width: 64,
            base_height: 47,
            head_width: 64,
            head_height: 48,
        }),
        overlay: None,
        mask: None,
    }
}

fn seed_build(store_dir: &Path, rows: Vec<SnapshotResult>) -> BuildId {
    let id = seed_first_shard(store_dir, rows, 1);
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let store = Store::open_fs(store_dir).await.unwrap();
        store.finalize(&id, false, DURATION_MS).await.unwrap();
    });
    id
}

fn seed_first_shard(store_dir: &Path, rows: Vec<SnapshotResult>, shard_count: u32) -> BuildId {
    let id = BuildId(ulid::Ulid::from_parts(1_765_000_000_000, 42));
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let store = Store::open_fs(store_dir).await.unwrap();
        store
            .create_build(&common::header(
                id,
                GitInfo {
                    commit: Some(COMMIT.into()),
                    branch: Some("feature/cards".into()),
                    pr: Some(PR),
                    repo: None,
                    pr_head_sha: None,
                },
                Some(BuildId(ulid::Ulid::from_parts(1_764_000_000_000, 1))),
                shard_count,
                rows.len() as u32,
            ))
            .await
            .unwrap();
        store
            .write_shard(&ShardResult {
                schema: SCHEMA_VERSION,
                build: id,
                index: 0,
                count: shard_count,
                rows,
            })
            .await
            .unwrap();
    });
    id
}

fn pending_rows() -> Vec<SnapshotResult> {
    let mut changed = row(
        "card--default",
        Verdict::Changed(changed_stats()),
        Some(1),
        Some(2),
    );
    changed.unstable = true;
    changed.hot_mismatch = true;
    vec![
        changed,
        row("card--new", Verdict::New, None, Some(3)),
        row(
            "broken--throws",
            Verdict::Errored(CaptureError {
                phase: CapturePhase::Play,
                nav: NavKind::Cold,
                message: "expected a | b\nto equal <c>".into(),
            }),
            Some(4),
            None,
        ),
        row(
            "button--primary",
            Verdict::Unchanged {
                tier: MatchTier::FileHash,
            },
            Some(5),
            Some(5),
        ),
    ]
}

fn passed_rows() -> Vec<SnapshotResult> {
    vec![row(
        "button--primary",
        Verdict::Unchanged {
            tier: MatchTier::PixelHash,
        },
        Some(5),
        Some(5),
    )]
}

#[derive(Debug, Clone)]
struct Recorded {
    method: Method,
    uri: String,
    headers: HeaderMap,
    body: Value,
}

#[derive(Default)]
struct Github {
    comments: Vec<(u64, String)>,
    next_id: u64,
    requests: Vec<Recorded>,
}

type Shared = Arc<Mutex<Github>>;

async fn github_api(
    State(state): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let mut gh = state.lock().unwrap();
    gh.requests.push(Recorded {
        method: method.clone(),
        uri: uri.to_string(),
        headers,
        body: body.clone(),
    });
    let path = uri.path();
    if path.starts_with("/repos/o/forbidden/") {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({ "message": "Resource not accessible by integration" })),
        )
            .into_response();
    }
    let page = uri
        .query()
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("page=")))
        .and_then(|p| p.parse::<usize>().ok())
        .unwrap_or(1);
    match (method, path) {
        (Method::GET, "/user") => (
            StatusCode::FORBIDDEN,
            axum::Json(json!({ "message": "Resource not accessible by integration" })),
        )
            .into_response(),
        (Method::GET, COMMENTS_PATH) => {
            let list: Vec<Value> = gh
                .comments
                .iter()
                .skip((page - 1) * 100)
                .take(100)
                .map(|(id, body)| {
                    json!({
                        "id": id,
                        "body": body,
                        "user": { "login": "github-actions[bot]", "type": "Bot" }
                    })
                })
                .collect();
            axum::Json(Value::Array(list)).into_response()
        }
        (Method::POST, COMMENTS_PATH) => {
            gh.next_id += 1;
            let id = 9000 + gh.next_id;
            gh.comments
                .push((id, body["body"].as_str().unwrap().to_owned()));
            (StatusCode::CREATED, axum::Json(json!({ "id": id }))).into_response()
        }
        (Method::PATCH, p) if p.starts_with("/repos/o/r/issues/comments/") => {
            let id: u64 = p.rsplit('/').next().unwrap().parse().unwrap();
            let comment = gh.comments.iter_mut().find(|(c, _)| *c == id).unwrap();
            comment.1 = body["body"].as_str().unwrap().to_owned();
            axum::Json(json!({ "id": id })).into_response()
        }
        (Method::POST, "/repos/o/r/check-runs") => {
            (StatusCode::CREATED, axum::Json(json!({ "id": 555 }))).into_response()
        }
        (Method::POST, p) if p.starts_with("/repos/o/r/statuses/") => {
            (StatusCode::CREATED, axum::Json(json!({ "id": 777 }))).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn mock_github(unrelated_comments: u64) -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(Github {
        comments: (1..=unrelated_comments)
            .map(|i| (i, format!("comment {i}")))
            .collect(),
        ..Github::default()
    }));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .fallback(github_api)
        .with_state(Arc::clone(&state));
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, app).await.unwrap();
            });
    });
    (base, state)
}

fn requests(state: &Shared) -> Vec<Recorded> {
    std::mem::take(&mut state.lock().unwrap().requests)
}

#[test]
fn renders_deterministic_markdown_and_appends_the_step_summary() {
    let dir = tempfile::tempdir().unwrap();
    let id = seed_build(&dir.path().join("store"), pending_rows());

    let out = storydiff(dir.path(), &["ci", "github", "--store", "store"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let md = stdout(&out);
    assert!(
        md.starts_with("<!-- storydiff:pr-comment -->\n## storydiff: failed\n"),
        "{md}"
    );
    assert!(
        md.contains(&format!(
            "Build `{id}` on `feature/cards` at `{}`",
            &COMMIT[..7]
        )),
        "{md}"
    );
    assert!(md.contains("took 1.2 s"), "{md}");
    assert!(md.contains("| 4 | 1 | 1 | 1 | 0 | 1 | 0 |"), "{md}");
    assert!(
        md.contains(
            "| `card--default` | default | changed, 256 px (8.333%), 64x47 -> 64x48 | pending | hot mismatch, unstable |"
        ),
        "{md}"
    );
    assert!(
        md.contains("| `card--new` | default | new | pending |  |"),
        "{md}"
    );
    assert!(
        md.contains(
            "| `broken--throws` | default | errored in play: expected a \\| b to equal &lt;c&gt; |  |  |"
        ),
        "{md}"
    );
    assert!(
        !md.contains("button--primary"),
        "unchanged rows stay out: {md}"
    );
    assert!(
        md.contains(&format!("storydiff review accept --build {id} --all")),
        "{md}"
    );
    assert!(
        !md.contains("storydiff report"),
        "no link without --report-url: {md}"
    );

    let again = storydiff(dir.path(), &["ci", "github", "--store", "store"]);
    assert_eq!(stdout(&again), md, "rendering is deterministic");

    let summary = dir.path().join("summary.md");
    std::fs::write(&summary, "previous step\n").unwrap();
    let out = storydiff(
        dir.path(),
        &[
            "ci",
            "github",
            &id.to_string(),
            "--store",
            "store",
            "--summary-file",
            "summary.md",
            "--report-url",
            "https://github.com/o/r/actions/runs/1",
            "--json",
        ],
    );
    assert_eq!(out.status.code(), Some(0));
    let report = json(&out);
    let markdown = report["markdown"].as_str().unwrap();
    assert!(
        markdown.contains("[Open the storydiff report](<https://github.com/o/r/actions/runs/1>)")
    );
    assert_eq!(report["build"], id.to_string());
    assert_eq!(report["status"], "failed");
    assert_eq!(report["comment_id"], Value::Null);
    assert_eq!(report["check_run_id"], Value::Null);
    assert_eq!(
        std::fs::read_to_string(&summary).unwrap(),
        format!("previous step\n{markdown}\n")
    );
}

#[test]
fn incomplete_builds_suggest_per_key_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let id = seed_first_shard(&dir.path().join("store"), pending_rows(), 2);
    let out = storydiff(dir.path(), &["ci", "github", "--store", "store"]);
    assert_eq!(out.status.code(), Some(0));
    let md = stdout(&out);
    assert!(
        md.contains("## storydiff: incomplete\n\n**Waiting for shard 1.**"),
        "{md}"
    );
    assert!(md.contains("| 4 | 1 | 1 | 1 | 0 | 1 | 0 |"), "{md}");
    assert!(!md.contains("took "), "{md}");
    assert!(!md.contains("--all"), "{md}");
    assert!(md.contains(&format!("storydiff finalize {id}")), "{md}");
    assert!(
        md.contains(&format!(
            "storydiff review accept --build {id} --key card--default@default@chromium"
        )),
        "{md}"
    );
}

#[test]
fn post_comment_creates_then_updates_one_sticky_comment() {
    let dir = tempfile::tempdir().unwrap();
    seed_build(&dir.path().join("store"), pending_rows());
    let (api, state) = mock_github(100);
    let args = [
        "ci",
        "github",
        "--store",
        "store",
        "--post-comment",
        "--repo",
        "o/r",
        "--token",
        TOKEN,
        "--api-base",
        &api,
        "--json",
    ];

    let first = storydiff(dir.path(), &args);
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let created = json(&first)["comment_id"].as_u64().unwrap();
    let calls = requests(&state);
    let lines: Vec<String> = calls
        .iter()
        .map(|r| format!("{} {}", r.method, r.uri))
        .collect();
    assert_eq!(
        lines,
        [
            "GET /user".to_owned(),
            format!("GET {COMMENTS_PATH}?per_page=100&page=1"),
            format!("GET {COMMENTS_PATH}?per_page=100&page=2"),
            format!("POST {COMMENTS_PATH}"),
        ]
    );
    for call in &calls {
        let header = |name: &str| call.headers.get(name).unwrap().to_str().unwrap().to_owned();
        assert_eq!(header("authorization"), format!("Bearer {TOKEN}"));
        assert_eq!(header("accept"), "application/vnd.github+json");
        assert_eq!(header("x-github-api-version"), "2022-11-28");
        assert!(header("user-agent").starts_with("storydiff/"));
    }
    assert!(
        calls[3].body["body"]
            .as_str()
            .unwrap()
            .starts_with("<!-- storydiff:pr-comment -->")
    );

    let second = storydiff(dir.path(), &args);
    assert_eq!(second.status.code(), Some(0));
    assert_eq!(json(&second)["comment_id"].as_u64(), Some(created));
    let lines: Vec<String> = requests(&state)
        .iter()
        .map(|r| format!("{} {}", r.method, r.uri))
        .collect();
    assert_eq!(
        lines,
        [
            "GET /user".to_owned(),
            format!("GET {COMMENTS_PATH}?per_page=100&page=1"),
            format!("GET {COMMENTS_PATH}?per_page=100&page=2"),
            format!("PATCH /repos/o/r/issues/comments/{created}"),
        ]
    );
    assert_eq!(
        state.lock().unwrap().comments.len(),
        101,
        "no duplicate comment"
    );
}

#[test]
fn check_run_reports_the_build_conclusion() {
    let dir = tempfile::tempdir().unwrap();
    seed_build(&dir.path().join("pending"), pending_rows());
    seed_build(&dir.path().join("passed"), passed_rows());
    let (api, state) = mock_github(0);
    let check = |store: &str, extra: &[&str]| {
        let mut args = vec![
            "ci",
            "github",
            "--store",
            store,
            "--check-run",
            "--repo",
            "o/r",
            "--token",
            TOKEN,
            "--api-base",
            &api,
            "--json",
        ];
        args.extend_from_slice(extra);
        let out = storydiff(dir.path(), &args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(json(&out)["check_run_id"], 555);
        let calls = requests(&state);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].method, Method::POST);
        assert_eq!(calls[0].uri, "/repos/o/r/check-runs");
        calls[0].body.clone()
    };

    let explicit_sha = "feedface00112233445566778899aabbccddeeff";
    let failing = check(
        "pending",
        &[
            "--sha",
            explicit_sha,
            "--check-name",
            "visual",
            "--report-url",
            "https://example.test/report/",
        ],
    );
    assert_eq!(failing["name"], "visual");
    assert_eq!(failing["head_sha"], explicit_sha);
    assert_eq!(failing["status"], "completed");
    assert_eq!(failing["conclusion"], "failure");
    assert_eq!(failing["details_url"], "https://example.test/report/");
    assert_eq!(
        failing["output"]["title"],
        "storydiff failed: 1 snapshot errored"
    );
    assert!(
        failing["output"]["summary"]
            .as_str()
            .unwrap()
            .contains("| 4 | 1 | 1 | 1 | 0 | 1 | 0 |")
    );

    let passing = check("passed", &[]);
    assert_eq!(passing["name"], "storydiff");
    assert_eq!(
        passing["head_sha"], COMMIT,
        "falls back to the build's commit"
    );
    assert_eq!(passing["conclusion"], "success");
    assert_eq!(
        passing["output"]["title"],
        "storydiff passed: No visual changes in 1 snapshot"
    );
    assert!(passing.get("details_url").is_none());
}

#[test]
fn bad_github_config_exits_3_without_network_calls() {
    let dir = tempfile::tempdir().unwrap();
    seed_build(&dir.path().join("store"), pending_rows());
    let (api, state) = mock_github(0);
    let base = ["ci", "github", "--store", "store", "--api-base", &api];
    let run = |extra: &[&str]| {
        let args: Vec<&str> = base.iter().chain(extra).copied().collect();
        storydiff(dir.path(), &args)
    };

    let no_token = run(&["--post-comment", "--repo", "o/r"]);
    assert_eq!(no_token.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&no_token.stderr).contains("GITHUB_TOKEN"));
    assert_eq!(
        run(&["--check-run", "--token", TOKEN]).status.code(),
        Some(3),
        "no repo"
    );
    for repo in ["o", "o/r/x", "../r", "o/..", "o r/x"] {
        let out = run(&["--post-comment", "--repo", repo, "--token", TOKEN]);
        assert_eq!(out.status.code(), Some(3), "{repo}");
    }
    assert!(requests(&state).is_empty());
}

#[test]
fn github_api_errors_exit_4() {
    let dir = tempfile::tempdir().unwrap();
    seed_build(&dir.path().join("store"), pending_rows());
    let (api, state) = mock_github(0);
    let out = storydiff(
        dir.path(),
        &[
            "ci",
            "github",
            "--store",
            "store",
            "--post-comment",
            "--repo",
            "o/forbidden",
            "--token",
            TOKEN,
            "--api-base",
            &api,
        ],
    );
    assert_eq!(out.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("403 Forbidden"), "{stderr}");
    assert!(stderr.contains("pull-requests: write"), "{stderr}");
    assert!(!stderr.contains(TOKEN), "{stderr}");
    assert_eq!(requests(&state).len(), 2);
}

#[test]
fn commit_status_reports_pending_success_and_failure() {
    let dir = tempfile::tempdir().unwrap();
    let changed_only: Vec<SnapshotResult> = pending_rows()
        .into_iter()
        .filter(|r| !matches!(r.verdict, Verdict::Errored(_)))
        .collect();
    seed_build(&dir.path().join("pending"), changed_only);
    seed_build(&dir.path().join("failed"), pending_rows());
    seed_build(
        &dir.path().join("passed"),
        vec![row(
            "button--primary",
            Verdict::Unchanged {
                tier: MatchTier::PixelHash,
            },
            Some(1),
            Some(1),
        )],
    );
    let (api, state) = mock_github(0);

    let post = |store: &str, extra: &[&str]| {
        let mut args = vec![
            "ci",
            "github",
            "--store",
            store,
            "--json",
            "--commit-status",
            "--repo",
            "o/r",
            "--token",
            TOKEN,
            "--api-base",
            &api,
        ];
        args.extend_from_slice(extra);
        let out = storydiff(dir.path(), &args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(json(&out)["commit_status_id"], 777);
        let calls = requests(&state);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].method, Method::POST);
        assert_eq!(calls[0].uri, format!("/repos/o/r/statuses/{COMMIT}"));
        calls[0].body.clone()
    };

    let pending = post(
        "pending",
        &[
            "--report-url",
            "https://review.example.workers.dev/#build=1",
        ],
    );
    assert_eq!(pending["state"], "pending");
    assert_eq!(pending["context"], "storydiff");
    assert_eq!(
        pending["target_url"],
        "https://review.example.workers.dev/#build=1"
    );

    let failed = post("failed", &[]);
    assert_eq!(failed["state"], "failure");

    let passed = post("passed", &[]);
    assert_eq!(passed["state"], "success");
}
