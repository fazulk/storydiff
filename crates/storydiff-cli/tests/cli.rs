use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use storydiff_image::{PngLevel, RgbaImage, encode_png};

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
