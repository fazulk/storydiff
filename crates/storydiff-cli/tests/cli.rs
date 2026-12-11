use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use storydiff_core::{
    AcceptPolicy, Browser, BuildHeader, BuildId, DiffOptions, EnvFingerprint, GitInfo,
    SCHEMA_VERSION, ShardResult, SnapshotResult, StorybookInfo, Verdict,
};
use storydiff_image::{PngLevel, RgbaImage, compare_pair_png, encode_png};
use storydiff_store::Store;

fn storydiff(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_storydiff"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "non-JSON stdout ({e}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn write_png(path: &Path, img: &RgbaImage) {
    std::fs::write(path, encode_png(img, PngLevel::Fast).unwrap()).unwrap();
}

#[test]
fn diff_reports_changes_and_writes_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let base = RgbaImage::filled(40, 30, [255, 255, 255, 255]).unwrap();
    let mut head = base.clone();
    for px in head.data.chunks_exact_mut(4).skip(40 * 10).take(40) {
        px.copy_from_slice(&[200, 0, 80, 255]);
    }
    write_png(&dir.path().join("base.png"), &base);
    write_png(&dir.path().join("same.png"), &base);
    write_png(&dir.path().join("head.png"), &head);

    let same = storydiff(dir.path(), &["diff", "base.png", "same.png", "--json"]);
    assert_eq!(same.status.code(), Some(0));
    assert_eq!(json(&same)["changed"], false);

    let changed = storydiff(
        dir.path(),
        &[
            "diff",
            "base.png",
            "head.png",
            "--overlay",
            "overlay.png",
            "--mask",
            "mask.png",
            "--json",
        ],
    );
    assert_eq!(changed.status.code(), Some(1));
    let report = json(&changed);
    assert_eq!(report["changed"], true);
    assert_eq!(report["stats"]["diff_pixels"], 40);
    assert!(dir.path().join("overlay.png").is_file());
    assert!(dir.path().join("mask.png").is_file());

    let tolerated = storydiff(
        dir.path(),
        &["diff", "base.png", "head.png", "--max-diff-pixels", "40"],
    );
    assert_eq!(tolerated.status.code(), Some(0));

    let missing = storydiff(dir.path(), &["diff", "base.png", "nope.png"]);
    assert_eq!(missing.status.code(), Some(3));
    std::fs::write(dir.path().join("junk.png"), b"not a png").unwrap();
    let junk = storydiff(dir.path(), &["diff", "base.png", "junk.png"]);
    assert_eq!(junk.status.code(), Some(3));
}

#[test]
fn bench_reports_every_case() {
    let dir = tempfile::tempdir().unwrap();
    let out = storydiff(
        dir.path(),
        &[
            "bench", "--width", "64", "--height", "48", "--runs", "2", "--json",
        ],
    );
    assert_eq!(out.status.code(), Some(0));
    let report = json(&out);
    let names: Vec<&str> = report["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 8, "{names:?}");
    assert!(names.contains(&"diff_100pct_aa_detect"), "{names:?}");
    assert!(names.contains(&"diff_100pct_include_aa"), "{names:?}");
    assert!(report["batch"]["images_per_sec"].as_f64().unwrap() > 0.0);
}

#[test]
fn bench_refuses_zero_runs() {
    let dir = tempfile::tempdir().unwrap();
    let out = storydiff(dir.path(), &["bench", "--runs", "0"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--runs must be at least 1"));
}

#[test]
fn usage_errors_exit_3_and_help_exits_0() {
    let dir = tempfile::tempdir().unwrap();
    let code = |args: &[&str]| storydiff(dir.path(), args).status.code();
    assert_eq!(code(&["--help"]), Some(0));
    assert_eq!(code(&["run"]), Some(3), "--storybook is required");
    assert_eq!(
        code(&["run", "--storybook", ".", "--shard", "0/2"]),
        Some(3)
    );
    assert_eq!(
        code(&["run", "--storybook", ".", "--viewport", "wide"]),
        Some(3)
    );
    assert_eq!(code(&["show", "--store", "missing"]), Some(3));
    assert_eq!(code(&["fsck", "--store", "missing"]), Some(3));
    assert_eq!(
        code(&["stories", "--storybook", "does-not-exist"]),
        Some(3),
        "a missing static directory is a usage error"
    );
}

#[test]
fn empty_store_has_no_latest_build_and_passes_fsck() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("store")).unwrap();
    std::fs::write(
        dir.path().join("store/store.json"),
        r#"{"schema":1,"format":1}"#,
    )
    .unwrap();
    let show = storydiff(dir.path(), &["show", "--store", "store"]);
    assert_eq!(show.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&show.stderr).contains("no builds"));
    let fsck = storydiff(dir.path(), &["fsck", "--store", "store", "--json"]);
    assert_eq!(fsck.status.code(), Some(0));
    assert_eq!(json(&fsck)["ok"], true);
}

/// A finalized one-snapshot build whose row changed, with its baseline, head, overlay, and mask
/// stored as real PNG blobs.
fn store_with_changed_build(store_dir: &Path) -> BuildId {
    let base = RgbaImage::filled(64, 48, [255, 255, 255, 255]).unwrap();
    let mut head = base.clone();
    for px in head.data.chunks_exact_mut(4).skip(64 * 20).take(64 * 4) {
        px.copy_from_slice(&[220, 20, 60, 255]);
    }
    let (base_png, head_png) = (
        encode_png(&base, PngLevel::Fast).unwrap(),
        encode_png(&head, PngLevel::Fast).unwrap(),
    );
    let cmp = compare_pair_png(&base_png, &head_png, &[], &DiffOptions::default()).unwrap();
    assert!(cmp.changed);
    let id = BuildId(ulid::Ulid::new());
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let store = Store::open_fs(store_dir).await.unwrap();
        for png in [
            base_png,
            head_png,
            cmp.overlay_png.unwrap(),
            cmp.mask_png.unwrap(),
        ] {
            store.put_blob(png.into()).await.unwrap();
        }
        store
            .create_build(&BuildHeader {
                schema: SCHEMA_VERSION,
                id,
                created_at: chrono::Utc::now(),
                git: GitInfo::default(),
                storybook: StorybookInfo {
                    source: "./storybook-static".into(),
                    index_version: 5,
                    story_count: 1,
                    story_list_hash: None,
                    known_story_list_hash: None,
                },
                env: EnvFingerprint {
                    os: "linux".into(),
                    arch: "x86_64".into(),
                    browser: Browser::Chromium,
                    browser_version: "159.0".into(),
                    storydiff_version: "0.1.0".into(),
                },
                baseline: None,
                baseline_reviews: None,
                shard_count: 1,
                diff: DiffOptions::default(),
                accept_policy: AcceptPolicy::default(),
                filter: Default::default(),
            })
            .await
            .unwrap();
        let row = SnapshotResult {
            key: "card--default@default@chromium".parse().unwrap(),
            title: "Card".into(),
            name: "Default".into(),
            import_path: "./card.stories.ts".into(),
            verdict: Verdict::Changed(cmp.stats),
            baseline: Some(cmp.base),
            head: Some(cmp.head),
            ignore_rects: Vec::new(),
            baseline_ignore_rects: Vec::new(),
            hot_mismatch: false,
            unstable: false,
            truncated: false,
            capture_ms: 5,
        };
        store
            .write_shard(&ShardResult {
                schema: SCHEMA_VERSION,
                build: id,
                index: 0,
                count: 1,
                rows: vec![row],
            })
            .await
            .unwrap();
        store.finalize(&id, false, 7).await.unwrap();
    });
    id
}

#[test]
fn report_exports_a_self_contained_build() {
    let dir = tempfile::tempdir().unwrap();
    let build = store_with_changed_build(&dir.path().join("store"));
    let out = storydiff(
        dir.path(),
        &["report", "--store", "store", "--out", "site", "--json"],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let summary = json(&out);
    assert_eq!(summary["build"], build.to_string());
    assert_eq!(summary["status"], "pending");
    assert_eq!(summary["blobs_copied"], 4);
    assert_eq!(summary["out_dir"], "site");
    assert_eq!(summary["index_html"], "site/index.html");

    let site = dir.path().join("site");
    for file in [
        "index.html",
        "data.js",
        "data.json",
        "assets/app.css",
        "assets/app.js",
    ] {
        assert!(site.join(file).is_file(), "{file}");
    }
    let data: Value =
        serde_json::from_slice(&std::fs::read(site.join("data.json")).unwrap()).unwrap();
    let urls = data["rows"][0]["urls"].as_object().unwrap();
    assert_eq!(urls.len(), 4);
    for url in urls.values() {
        let png = std::fs::read(site.join(url.as_str().unwrap())).unwrap();
        assert!(png.starts_with(b"\x89PNG"), "{url}");
    }

    let named = storydiff(
        dir.path(),
        &[
            "report",
            &build.to_string(),
            "--store",
            "store",
            "--out",
            "named",
        ],
    );
    assert_eq!(named.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&named.stdout)
            .trim()
            .ends_with("named/index.html")
    );
    let unknown = storydiff(
        dir.path(),
        &[
            "report",
            &BuildId(ulid::Ulid::new()).to_string(),
            "--store",
            "store",
        ],
    );
    assert_eq!(unknown.status.code(), Some(3));
    assert_eq!(
        storydiff(dir.path(), &["report", "--store", "missing"])
            .status
            .code(),
        Some(3)
    );
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn http_get(addr: &str, path: &str) -> String {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn serve_listens_on_an_ephemeral_port_and_serves_the_api() {
    use std::io::BufRead;
    let dir = tempfile::tempdir().unwrap();
    let build = store_with_changed_build(&dir.path().join("store"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_storydiff"))
        .current_dir(dir.path())
        .args(["serve", "--store", "store", "--port", "0", "--read-only"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let _server = KillOnDrop(child);
    let mut line = String::new();
    std::io::BufReader::new(stdout)
        .read_line(&mut line)
        .unwrap();
    let addr = line
        .trim()
        .strip_prefix("storydiff review UI listening on http://")
        .and_then(|rest| rest.strip_suffix('/'))
        .unwrap_or_else(|| panic!("unexpected banner {line:?}"));
    assert!(
        addr.starts_with("127.0.0.1:") && !addr.ends_with(":0"),
        "{addr}"
    );

    let health = http_get(addr, "/api/health");
    assert!(health.starts_with("HTTP/1.1 200"), "{health}");
    assert!(health.contains(r#""read_only":true"#), "{health}");
    let builds = http_get(addr, "/api/builds");
    assert!(builds.contains(&build.to_string()), "{builds}");
    let page = http_get(addr, "/");
    assert!(page.contains("storydiff review"), "{page}");
}

#[test]
fn serve_refuses_a_missing_store() {
    let dir = tempfile::tempdir().unwrap();
    let out = storydiff(dir.path(), &["serve", "--store", "missing", "--port", "0"]);
    assert_eq!(out.status.code(), Some(3));
}
