use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use chrono::DateTime;
use reqwest::StatusCode;
use serde_json::{Value, json};
use storydiff_core::{
    AcceptPolicy, BlobId, Browser, BuildHeader, BuildId, BuildStatus, CaptureError, CapturePhase,
    Decision, DiffOptions, DiffStats, Digest, EnvFingerprint, GitInfo, ImageRef, MatchTier,
    NavKind, PixelHash, Rect, Reviewer, ReviewerKind, SCHEMA_VERSION, ShardResult, SnapshotKey,
    SnapshotResult, StorybookInfo, Verdict,
};
use storydiff_server::{ServerConfig, ServerError, export_static_report, serve};
use storydiff_store::{Store, StoreError};
use tokio::sync::oneshot;
use ulid::Ulid;

const CHANGED: &str = "button--primary@default@chromium";
const NEW: &str = "button--new@default@chromium";
const REMOVED: &str = "button--gone@default@chromium";
const SAME: &str = "button--same@default@chromium";

fn build_id(seq: u64) -> BuildId {
    BuildId(Ulid::from_parts(1_765_000_000_000 + seq, 0))
}

fn header(id: BuildId, shard_count: u32) -> BuildHeader {
    BuildHeader {
        schema: SCHEMA_VERSION,
        id,
        created_at: DateTime::from_timestamp(1_765_000_000, 0).unwrap(),
        git: GitInfo {
            commit: Some("0123456789abcdef".into()),
            branch: Some("feature/x".into()),
            pr: Some(7),
            repo: None,
            pr_head_sha: None,
        },
        storybook: StorybookInfo {
            source: "./storybook-static".into(),
            index_version: 5,
            story_count: 4,
            story_list_hash: None,
            known_story_list_hash: None,
        },
        env: EnvFingerprint {
            os: "macos".into(),
            arch: "aarch64".into(),
            browser: Browser::Chromium,
            browser_version: "159.0".into(),
            storydiff_version: "0.1.0".into(),
        },
        baseline: None,
        baseline_reviews: None,
        shard_count,
        diff: DiffOptions::default(),
        accept_policy: AcceptPolicy::default(),
        filter: Default::default(),
    }
}

struct Images {
    base: ImageRef,
    head: ImageRef,
    overlay: BlobId,
    mask: BlobId,
    new: ImageRef,
    gone: ImageRef,
    same: ImageRef,
}

async fn image(store: &Store, tag: &str) -> ImageRef {
    let png = Bytes::from(format!("\u{89}PNG fake image {tag}"));
    let bytes = png.len() as u64;
    let blob = store.put_blob(png).await.unwrap();
    ImageRef {
        blob,
        pixels: PixelHash(blob.0),
        width: 120,
        height: 80,
        bytes,
    }
}

fn row(
    key: &str,
    verdict: Verdict,
    baseline: Option<ImageRef>,
    head: Option<ImageRef>,
) -> SnapshotResult {
    let key: SnapshotKey = key.parse().unwrap();
    SnapshotResult {
        title: "Example/Button".into(),
        name: key.story_id.to_string(),
        key,
        import_path: "./button.stories.ts".into(),
        verdict,
        baseline,
        head,
        ignore_rects: Vec::new(),
        baseline_ignore_rects: Vec::new(),
        hot_mismatch: false,
        unstable: false,
        truncated: false,
        capture_ms: 42,
    }
}

fn shard(build: BuildId, index: u32, count: u32, rows: Vec<SnapshotResult>) -> ShardResult {
    ShardResult {
        schema: SCHEMA_VERSION,
        build,
        index,
        count,
        rows,
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Arc<Store>,
    errored_build: BuildId,
    complete: BuildId,
    sharded: BuildId,
    images: Images,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_fs(dir.path().join("store")).await.unwrap();
    let images = Images {
        base: image(&store, "base").await,
        head: image(&store, "head!").await,
        overlay: store
            .put_blob(Bytes::from_static(b"overlay"))
            .await
            .unwrap(),
        mask: store.put_blob(Bytes::from_static(b"mask")).await.unwrap(),
        new: image(&store, "new").await,
        gone: image(&store, "gone-away").await,
        same: image(&store, "same-same").await,
    };

    let errored_build = build_id(1);
    store.create_build(&header(errored_build, 1)).await.unwrap();
    let errored = Verdict::Errored(CaptureError {
        phase: CapturePhase::Play,
        nav: NavKind::Cold,
        message: "play function threw".into(),
    });
    store
        .write_shard(&shard(
            errored_build,
            0,
            1,
            vec![row(CHANGED, errored, None, None)],
        ))
        .await
        .unwrap();
    store.finalize(&errored_build, false, 10).await.unwrap();

    let complete = build_id(2);
    store.create_build(&header(complete, 1)).await.unwrap();
    let stats = DiffStats {
        diff_pixels: 96,
        aa_pixels: 4,
        sub_threshold_pixels: 0,
        ignored_pixels: 0,
        overflow_pixels: 0,
        total_pixels: 9600,
        diff_ratio: 0.01,
        max_delta: 0.5,
        bbox: Some(Rect {
            x: 8,
            y: 8,
            width: 12,
            height: 8,
        }),
        regions: vec![Rect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        }],
        size_changed: false,
        dimension_change: None,
        overlay: Some(images.overlay),
        mask: Some(images.mask),
    };
    let rows = vec![
        row(
            CHANGED,
            Verdict::Changed(stats),
            Some(images.base),
            Some(images.head),
        ),
        row(NEW, Verdict::New, None, Some(images.new)),
        row(REMOVED, Verdict::Removed, Some(images.gone), None),
        row(
            SAME,
            Verdict::Unchanged {
                tier: MatchTier::PixelHash,
            },
            Some(images.same),
            Some(images.same),
        ),
    ];
    store
        .write_shard(&shard(complete, 0, 1, rows))
        .await
        .unwrap();
    store.finalize(&complete, false, 1234).await.unwrap();

    let sharded = build_id(3);
    store.create_build(&header(sharded, 2)).await.unwrap();
    store
        .write_shard(&shard(
            sharded,
            0,
            2,
            vec![row(NEW, Verdict::New, None, Some(images.new))],
        ))
        .await
        .unwrap();

    Fixture {
        _dir: dir,
        store: Arc::new(store),
        errored_build,
        complete,
        sharded,
        images,
    }
}

struct Running {
    base: String,
    client: reqwest::Client,
    _shutdown: oneshot::Sender<()>,
}

impl Running {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    async fn get(&self, path: &str) -> reqwest::Response {
        self.client.get(self.url(path)).send().await.unwrap()
    }

    fn review(&self, build: BuildId, body: Value) -> reqwest::RequestBuilder {
        self.client
            .post(self.url(&format!("/api/builds/{build}/reviews")))
            .header("X-Storydiff-Request", "1")
            .json(&body)
    }
}

async fn start(store: Arc<Store>, config: ServerConfig) -> Running {
    let bound = serve(store, "127.0.0.1:0".parse().unwrap(), config)
        .await
        .unwrap();
    let base = format!("http://{}", bound.addr());
    let (shutdown, signal) = oneshot::channel::<()>();
    tokio::spawn(bound.run_until_shutdown(async {
        let _ = signal.await;
    }));
    Running {
        base,
        client: reqwest::Client::new(),
        _shutdown: shutdown,
    }
}

fn header_of<'a>(response: &'a reqwest::Response, name: &str) -> &'a str {
    response
        .headers()
        .get(name)
        .unwrap_or_else(|| panic!("missing {name}"))
        .to_str()
        .unwrap()
}

fn row_of<'a>(build: &'a Value, key: &str) -> &'a Value {
    build["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == key)
        .unwrap_or_else(|| panic!("no row {key}"))
}

#[tokio::test]
async fn ui_assets_are_served_with_security_headers() {
    let f = fixture().await;
    let server = start(f.store.clone(), ServerConfig::default()).await;
    for (path, content_type, needle) in [
        (
            "/",
            "text/html",
            r#"<script src="./assets/app.js" defer></script>"#,
        ),
        ("/assets/app.css", "text/css", "--diff-changed: #ff0050"),
        (
            "/assets/app.js",
            "text/javascript",
            "__STORYDIFF_STATIC_DATA__",
        ),
    ] {
        let response = server.get(path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert!(header_of(&response, "content-type").starts_with(content_type));
        assert_eq!(header_of(&response, "x-content-type-options"), "nosniff");
        let csp = header_of(&response, "content-security-policy").to_owned();
        assert!(csp.contains("default-src 'self'"), "{csp}");
        assert!(csp.contains("script-src 'self'"), "{csp}");
        assert!(response.text().await.unwrap().contains(needle), "{path}");
    }
    assert_eq!(server.get("/nope").await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn health_reports_server_mode() {
    let f = fixture().await;
    let open = start(f.store.clone(), ServerConfig::default()).await;
    let response = open.get("/api/health").await;
    assert_eq!(header_of(&response, "cache-control"), "no-store");
    let health: Value = response.json().await.unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(health["read_only"], false);
    assert_eq!(health["auth_required"], false);

    let locked = start(
        f.store.clone(),
        ServerConfig {
            read_only: true,
            api_token: Some("secret".into()),
            default_reviewer: Some("jane".into()),
        },
    )
    .await;
    let health: Value = locked.get("/api/health").await.json().await.unwrap();
    assert_eq!(health["read_only"], true);
    assert_eq!(health["auth_required"], true);
    assert_eq!(health["default_reviewer"], "jane");
    assert!(!health.to_string().contains("secret"));
}

#[tokio::test]
async fn builds_are_listed_newest_first() {
    let f = fixture().await;
    let server = start(f.store.clone(), ServerConfig::default()).await;
    let response = server.get("/api/builds").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, "cache-control"), "no-store");
    let body: Value = response.json().await.unwrap();
    let builds = body["builds"].as_array().unwrap();
    let ids: Vec<String> = builds
        .iter()
        .map(|b| b["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        ids,
        [f.sharded, f.complete, f.errored_build].map(|id| id.to_string())
    );

    let sharded = &builds[0];
    assert_eq!(sharded["complete"], false);
    assert_eq!(sharded["status"], "incomplete");
    assert_eq!(
        sharded["counts"]["total"], 1,
        "counted from the shards written so far"
    );
    assert_eq!(sharded["counts"]["new"], 1);
    assert_eq!(sharded["duration_ms"], Value::Null);

    let complete = &builds[1];
    assert_eq!(complete["complete"], true);
    assert_eq!(complete["status"], "pending");
    assert_eq!(complete["counts"]["total"], 4);
    assert_eq!(complete["counts"]["changed"], 1);
    assert_eq!(complete["duration_ms"], 1234);
    assert_eq!(complete["review_count"], 0);
    assert_eq!(complete["git"]["pr"], 7);
    assert_eq!(builds[2]["status"], "failed");
}

#[tokio::test]
async fn build_detail_folds_decisions_and_links_images() {
    let f = fixture().await;
    let server = start(f.store.clone(), ServerConfig::default()).await;
    let response = server.get(&format!("/api/builds/{}", f.complete)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, "cache-control"), "no-store");
    let build: Value = response.json().await.unwrap();
    assert_eq!(build["header"]["id"], f.complete.to_string());
    assert_eq!(build["status"], "pending");
    assert_eq!(build["complete"], true);
    assert_eq!(build["counts"]["total"], 4);
    assert_eq!(build["rows"].as_array().unwrap().len(), 4);

    let blob = |id: BlobId| format!("/api/blobs/{id}");
    let changed = row_of(&build, CHANGED);
    assert_eq!(changed["story_id"], "button--primary");
    assert_eq!(changed["mode"], "default");
    assert_eq!(changed["browser"], "chromium");
    assert_eq!(changed["title"], "Example/Button");
    assert_eq!(changed["verdict"]["kind"], "changed");
    assert_eq!(changed["verdict"]["diff_pixels"], 96);
    assert_eq!(changed["decision"], "pending");
    assert_eq!(changed["needs_review"], true);
    assert_eq!(changed["capture_ms"], 42);
    assert_eq!(changed["urls"]["baseline"], blob(f.images.base.blob));
    assert_eq!(changed["urls"]["head"], blob(f.images.head.blob));
    assert_eq!(changed["urls"]["overlay"], blob(f.images.overlay));
    assert_eq!(changed["urls"]["mask"], blob(f.images.mask));

    let new = row_of(&build, NEW);
    assert_eq!(new["urls"]["baseline"], Value::Null);
    assert_eq!(new["urls"]["head"], blob(f.images.new.blob));
    let removed = row_of(&build, REMOVED);
    assert_eq!(removed["urls"]["baseline"], blob(f.images.gone.blob));
    assert_eq!(removed["decision"], "pending");
    let same = row_of(&build, SAME);
    assert_eq!(same["decision"], "none");
    assert_eq!(same["needs_review"], false);
    assert_eq!(same["urls"]["overlay"], Value::Null);

    assert_eq!(
        server.get("/api/builds/not-a-ulid").await.status(),
        StatusCode::BAD_REQUEST
    );
    let missing = server.get(&format!("/api/builds/{}", build_id(99))).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert!(missing.json::<Value>().await.unwrap()["error"].is_string());
}

#[tokio::test]
async fn blobs_are_served_verbatim_and_ids_are_validated() {
    let f = fixture().await;
    let server = start(f.store.clone(), ServerConfig::default()).await;
    let id = f.images.head.blob;
    let response = server.get(&format!("/api/blobs/{id}")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, "content-type"), "image/png");
    assert_eq!(
        header_of(&response, "cache-control"),
        "public, max-age=31536000, immutable"
    );
    assert_eq!(header_of(&response, "x-content-type-options"), "nosniff");
    let expected = f.store.get_blob(&id).await.unwrap().unwrap();
    assert_eq!(response.bytes().await.unwrap(), expected);

    let upper = id.to_string().to_uppercase();
    for bad in [
        "nothex",
        "..%2F..%2Fstore.json",
        "..%2Fblobs%2Fab",
        upper.as_str(),
        &id.to_string()[1..],
    ] {
        let response = server.get(&format!("/api/blobs/{bad}")).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
    let unknown = BlobId(Digest::from_bytes([0xab; 32]));
    assert_eq!(
        server.get(&format!("/api/blobs/{unknown}")).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn review_writes_need_the_csrf_header_and_a_same_origin_caller() {
    let f = fixture().await;
    let server = start(f.store.clone(), ServerConfig::default()).await;
    let body = json!({ "decision": "accept", "keys": [CHANGED] });
    let url = server.url(&format!("/api/builds/{}/reviews", f.complete));

    let no_header = server.client.post(&url).json(&body).send().await.unwrap();
    assert_eq!(no_header.status(), StatusCode::FORBIDDEN);
    let wrong_value = server
        .client
        .post(&url)
        .header("X-Storydiff-Request", "yes")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_value.status(), StatusCode::FORBIDDEN);
    let cross_site = server
        .review(f.complete, body.clone())
        .header("Origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);
    let form = server
        .client
        .post(&url)
        .header("X-Storydiff-Request", "1")
        .header("Content-Type", "text/plain")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(form.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(f.store.reviews(&f.complete).await.unwrap().is_empty());

    let same_origin = server
        .review(f.complete, body)
        .header("Origin", server.base.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(same_origin.status(), StatusCode::CREATED);
    assert_eq!(header_of(&same_origin, "cache-control"), "no-store");
}

#[tokio::test]
async fn read_only_servers_refuse_reviews() {
    let f = fixture().await;
    let server = start(
        f.store.clone(),
        ServerConfig {
            read_only: true,
            ..ServerConfig::default()
        },
    )
    .await;
    let response = server
        .review(f.complete, json!({ "decision": "accept", "all": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(f.store.reviews(&f.complete).await.unwrap().is_empty());
}

#[tokio::test]
async fn review_writes_need_the_bearer_token_when_one_is_set() {
    let f = fixture().await;
    let server = start(
        f.store.clone(),
        ServerConfig {
            api_token: Some("s3cret-token".into()),
            ..ServerConfig::default()
        },
    )
    .await;
    let body = json!({ "decision": "reject", "keys": [NEW] });
    let missing = server
        .review(f.complete, body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    for wrong in [
        "Bearer s3cret-toke",
        "Bearer s3cret-token2",
        "s3cret-token",
        "Basic s3cret-token",
    ] {
        let response = server
            .review(f.complete, body.clone())
            .header("Authorization", wrong)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{wrong}");
    }
    assert!(f.store.reviews(&f.complete).await.unwrap().is_empty());
    let ok = server
        .review(f.complete, body)
        .header("Authorization", "Bearer s3cret-token")
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::CREATED);
    let result: Value = ok.json().await.unwrap();
    assert_eq!(row_of(&result["build"], NEW)["decision"], "rejected");
    assert_eq!(result["build"]["status"], "rejected");
}

#[tokio::test]
async fn accepting_keys_pins_head_pixels_and_persists() {
    let f = fixture().await;
    let server = start(
        f.store.clone(),
        ServerConfig {
            default_reviewer: Some("default-dana".into()),
            ..ServerConfig::default()
        },
    )
    .await;
    let response = server
        .review(
            f.complete,
            json!({
                "decision": "accept",
                "keys": [CHANGED],
                "reviewer": "  jane  ",
                "comment": "intentional padding change",
            }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let result: Value = response.json().await.unwrap();
    let event = &result["event"];
    assert_eq!(event["decision"], "accept");
    assert_eq!(
        event["reviewer"],
        json!({ "kind": "human", "name": "jane" })
    );
    assert_eq!(event["comment"], "intentional padding change");
    assert_eq!(
        event["scope"],
        json!({
            "kind": "targets",
            "targets": [{ "key": CHANGED, "head": f.images.head.pixels.to_string() }],
        })
    );
    let build = &result["build"];
    assert_eq!(row_of(build, CHANGED)["decision"], "accepted");
    assert_eq!(row_of(build, NEW)["decision"], "pending");
    assert_eq!(build["status"], "pending");
    assert_eq!(build["reviews"].as_array().unwrap().len(), 1);

    let rest = server
        .review(
            f.complete,
            json!({ "decision": "accept", "keys": [NEW, REMOVED] }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(rest.status(), StatusCode::CREATED);
    let rest: Value = rest.json().await.unwrap();
    assert_eq!(rest["event"]["reviewer"]["name"], "default-dana");
    assert_eq!(rest["event"]["comment"], Value::Null);
    assert_eq!(
        rest["event"]["scope"]["targets"][1],
        json!({ "key": REMOVED, "head": null }),
        "a removal pins no head"
    );
    assert_eq!(rest["build"]["status"], "accepted");

    let stored = f.store.load_build(&f.complete).await.unwrap().unwrap();
    assert_eq!(stored.status, BuildStatus::Accepted);
    assert_eq!(stored.reviews.len(), 2);
    let report = f.store.fsck().await.unwrap();
    assert!(report.is_ok(), "{:?}", report.errors);
    assert_eq!(report.reviews_checked, 2);

    let refreshed: Value = server
        .get(&format!("/api/builds/{}", f.complete))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(refreshed["status"], "accepted");
    assert_eq!(row_of(&refreshed, REMOVED)["decision"], "accepted");
}

#[tokio::test]
async fn review_requests_are_validated() {
    let f = fixture().await;
    let server = start(f.store.clone(), ServerConfig::default()).await;
    let bad_requests = [
        (f.complete, json!({ "decision": "accept" })),
        (
            f.complete,
            json!({ "decision": "accept", "all": true, "keys": [CHANGED] }),
        ),
        (f.complete, json!({ "decision": "accept", "keys": [] })),
        (
            f.complete,
            json!({ "decision": "accept", "keys": ["not a key"] }),
        ),
        (
            f.complete,
            json!({ "decision": "accept", "keys": ["button--missing@default@chromium"] }),
        ),
        (
            f.complete,
            json!({ "decision": "approve", "keys": [CHANGED] }),
        ),
        (
            f.complete,
            json!({ "decision": "accept", "keys": [CHANGED], "extra": 1 }),
        ),
        (
            f.complete,
            json!({ "decision": "accept", "keys": [CHANGED], "comment": "x".repeat(10_001) }),
        ),
        (f.sharded, json!({ "decision": "accept", "all": true })),
    ];
    for (build, body) in bad_requests {
        let response = server.review(build, body.clone()).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
        let error: Value = response.json().await.unwrap();
        assert!(error["error"].is_string(), "{body}");
    }
    let sharded_all = server
        .review(f.sharded, json!({ "decision": "accept", "all": true }))
        .send()
        .await
        .unwrap();
    let message: Value = sharded_all.json().await.unwrap();
    assert!(
        message["error"]
            .as_str()
            .unwrap()
            .contains("incomplete build"),
        "{message}"
    );
    let invalid_id = server
        .client
        .post(server.url("/api/builds/nope/reviews"))
        .header("X-Storydiff-Request", "1")
        .json(&json!({ "decision": "accept", "all": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_id.status(), StatusCode::BAD_REQUEST);
    let unknown = server
        .review(build_id(99), json!({ "decision": "accept", "all": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    for build in [f.complete, f.sharded] {
        assert!(f.store.reviews(&build).await.unwrap().is_empty());
    }

    let sharded_key = server
        .review(f.sharded, json!({ "decision": "accept", "keys": [NEW] }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        sharded_key.status(),
        StatusCode::CREATED,
        "explicit keys work before finalize"
    );
    let all = server
        .review(f.complete, json!({ "decision": "reject", "all": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(all.status(), StatusCode::CREATED);
    let all: Value = all.json().await.unwrap();
    assert_eq!(all["event"]["scope"], json!({ "kind": "all" }));
    assert_eq!(all["build"]["status"], "rejected");
}

#[tokio::test]
async fn loopback_servers_refuse_foreign_hosts() {
    let f = fixture().await;
    let server = start(f.store.clone(), ServerConfig::default()).await;
    let rebound = server
        .client
        .get(server.url("/api/builds"))
        .header("Host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(rebound.status(), StatusCode::FORBIDDEN);
    let local = server
        .client
        .get(server.url("/api/builds"))
        .header("Host", "localhost:7700")
        .send()
        .await
        .unwrap();
    assert_eq!(local.status(), StatusCode::OK);
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[tokio::test]
async fn static_report_is_self_contained() {
    let f = fixture().await;
    storydiff_engine::append_review(
        &f.store,
        &f.complete,
        Decision::Reject,
        Some(&[NEW.parse().unwrap()]),
        Reviewer {
            kind: ReviewerKind::Human,
            name: "mallory".into(),
        },
        Some("</script><script>alert(1)</script>".into()),
    )
    .await
    .unwrap();
    let out = tempfile::tempdir().unwrap();
    let dir = out.path().join("report");
    let summary = export_static_report(&f.store, &f.complete, &dir)
        .await
        .unwrap();
    assert_eq!(summary.build, f.complete);
    assert_eq!(summary.out_dir, dir);
    assert_eq!(summary.status, BuildStatus::Rejected);
    assert_eq!(
        summary.blobs_copied, 7,
        "base, head, overlay, mask, new, gone, same"
    );

    let index = String::from_utf8(read(&dir.join("index.html"))).unwrap();
    let data_at = index.find(r#"<script src="./data.js"></script>"#).unwrap();
    let app_at = index
        .find(r#"<script src="./assets/app.js" defer></script>"#)
        .unwrap();
    assert!(data_at < app_at, "data.js must load before app.js");
    assert!(!index.contains("storydiff:static-data"));
    assert!(read(&dir.join("assets/app.css")).starts_with(b":root"));
    assert!(!read(&dir.join("assets/app.js")).is_empty());

    let data: Value = serde_json::from_slice(&read(&dir.join("data.json"))).unwrap();
    assert_eq!(data["header"]["id"], f.complete.to_string());
    assert_eq!(data["status"], "rejected");
    assert_eq!(
        data["reviews"][0]["comment"],
        "</script><script>alert(1)</script>"
    );
    let mut linked = 0;
    for row in data["rows"].as_array().unwrap() {
        for url in row["urls"]
            .as_object()
            .unwrap()
            .values()
            .filter_map(Value::as_str)
        {
            assert!(
                url.starts_with("assets/blobs/") && url.ends_with(".png"),
                "{url}"
            );
            let id: Digest = url["assets/blobs/".len()..url.len() - 4].parse().unwrap();
            let expected = f.store.get_blob(&BlobId(id)).await.unwrap().unwrap();
            assert_eq!(read(&dir.join(url)), expected, "{url}");
            linked += 1;
        }
    }
    assert_eq!(
        linked, 8,
        "the unchanged row links its image as both baseline and head"
    );

    let script = String::from_utf8(read(&dir.join("data.js"))).unwrap();
    assert!(!script.contains("</script"), "{script}");
    let payload = script
        .strip_prefix("window.__STORYDIFF_STATIC_DATA__ = ")
        .and_then(|s| s.strip_suffix(";\n"))
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(payload).unwrap(), data);

    let again = export_static_report(&f.store, &f.complete, &dir)
        .await
        .unwrap();
    assert_eq!(
        again, summary,
        "re-exporting into the same directory converges"
    );

    let missing = export_static_report(&f.store, &build_id(99), &dir).await;
    assert!(matches!(
        missing,
        Err(ServerError::Store(StoreError::BuildNotFound(_)))
    ));

    let stale = dir.join("assets/blobs/stale.png");
    std::fs::write(&stale, b"old-build-image").unwrap();
    export_static_report(&f.store, &f.complete, &dir)
        .await
        .unwrap();
    assert!(!stale.exists(), "re-export must prune stale report blobs");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let sym_out = out.path().join("sym-report");
        std::fs::create_dir_all(&sym_out).unwrap();
        let outside = out.path().join("outside.txt");
        std::fs::write(&outside, b"keep").unwrap();
        symlink(&outside, sym_out.join("index.html")).unwrap();
        assert!(
            export_static_report(&f.store, &f.complete, &sym_out)
                .await
                .is_err()
        );
        assert_eq!(read(&outside), b"keep");

        let outside_dir = out.path().join("outside-dir");
        std::fs::create_dir_all(&outside_dir).unwrap();
        let sym_root = out.path().join("sym-root");
        symlink(&outside_dir, &sym_root).unwrap();
        assert!(
            export_static_report(&f.store, &f.complete, &sym_root)
                .await
                .is_err()
        );
        assert!(std::fs::read_dir(&outside_dir).unwrap().next().is_none());
    }
}

#[tokio::test]
async fn empty_configured_bearer_token_still_refuses_writes() {
    let f = fixture().await;
    let server = start(
        f.store.clone(),
        ServerConfig {
            api_token: Some(String::new()),
            ..Default::default()
        },
    )
    .await;
    let response = server
        .review(
            f.complete,
            json!({ "decision": "accept", "keys": [CHANGED] }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
