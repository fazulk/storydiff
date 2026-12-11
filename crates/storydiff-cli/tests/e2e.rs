use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use serde_json::Value;

static ONE_CHROMIUM_AT_A_TIME: Mutex<()> = Mutex::new(());

const FRAMEWORKS: [&str; 3] = ["react", "vue", "solid"];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn storybook(framework: &str) -> Option<PathBuf> {
    let dir = repo_root().join(format!("fixtures/storybooks/{framework}/storybook-static"));
    if !dir.join("index.json").is_file() {
        eprintln!(
            "skipping {framework}: {} is not built (run fixtures/storybooks/build-all.sh)",
            dir.display()
        );
        return None;
    }
    let browser = Command::new(env!("CARGO_BIN_EXE_storydiff"))
        .args(["browser", "path"])
        .output()
        .unwrap();
    if !browser.status.success() {
        eprintln!("skipping {framework}: no Chromium found");
        return None;
    }
    Some(dir)
}

struct GitlessWorkdir {
    dir: tempfile::TempDir,
}

struct Ran {
    code: i32,
    json: Value,
    stderr: String,
}

impl GitlessWorkdir {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn run(&self, args: &[&str]) -> Ran {
        let out = Command::new(env!("CARGO_BIN_EXE_storydiff"))
            .current_dir(self.path())
            .args(args)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let json = if stdout.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&stdout).unwrap_or_else(|e| {
                panic!(
                    "storydiff {args:?} printed non-JSON ({e}):\n{stdout}\nstderr:\n{}",
                    String::from_utf8_lossy(&out.stderr)
                )
            })
        };
        Ran {
            code: out.status.code().expect("storydiff was killed by a signal"),
            json,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    fn capture(&self, storybook: &Path, extra: &[&str]) -> Ran {
        let storybook = storybook.to_str().unwrap();
        let mut args = vec![
            "run",
            "--storybook",
            storybook,
            "--store",
            "store",
            "--branch",
            "main",
            "--concurrency",
            "4",
            "--json",
        ];
        args.extend_from_slice(extra);
        self.run(&args)
    }

    fn assert_fsck_clean(&self) {
        let fsck = self.run(&["fsck", "--store", "store", "--json"]);
        assert_eq!(fsck.json["errors"], Value::Array(vec![]), "{}", fsck.json);
        assert_eq!(fsck.code, 0);
        assert!(fsck.json["blobs_checked"].as_u64().unwrap() > 0);
    }
}

fn rows(json: &Value) -> &Vec<Value> {
    json["rows"].as_array().expect("rows")
}

fn kind(row: &Value) -> &str {
    row["verdict"]["kind"].as_str().unwrap()
}

fn row<'a>(json: &'a Value, key: &str) -> &'a Value {
    rows(json)
        .iter()
        .find(|r| r["key"] == key)
        .unwrap_or_else(|| panic!("no row {key} in {}", json["rows"]))
}

fn keys(json: &Value) -> Vec<String> {
    rows(json)
        .iter()
        .map(|r| r["key"].as_str().unwrap().to_owned())
        .collect()
}

fn key(story: &str, mode: &str) -> String {
    format!("{story}@{mode}@chromium")
}

const CAPTURED: [(&str, &str); 12] = [
    ("button--primary", "default"),
    ("button--secondary", "default"),
    ("chromatic-params--delayed", "default"),
    ("chromatic-params--responsive", "1200px"),
    ("chromatic-params--responsive", "375px"),
    ("dynamic--ignore-mask", "default"),
    ("globals--locale", "en"),
    ("globals--locale", "fr"),
    ("globals--locale-expected", "en"),
    ("globals--locale-expected", "fr"),
    ("interactive--play-toggle", "default"),
    ("motion--spinner", "default"),
];

fn framework_parity(framework: &str) {
    let _serial = ONE_CHROMIUM_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(storybook) = storybook(framework) else {
        return;
    };

    let full = GitlessWorkdir::new();
    let first = full.capture(&storybook, &[]);
    assert_eq!(first.code, 2, "a story errored: {}", first.json);
    assert_eq!(first.json["status"], "failed");
    let errored = row(&first.json, &key("broken--throws", "default"));
    assert_eq!(kind(errored), "errored", "{errored}");
    assert!(
        errored["verdict"]["message"]
            .as_str()
            .unwrap()
            .contains("intentional render failure"),
        "{errored}"
    );
    let disabled = row(&first.json, &key("chromatic-params--disabled", "default"));
    assert_eq!(disabled["verdict"]["kind"], "skipped");
    assert_eq!(disabled["verdict"]["reason"], "disabled");
    for (story, mode) in CAPTURED {
        let r = row(&first.json, &key(story, mode));
        assert_eq!(kind(r), "new", "{framework} {story}@{mode}: {r}");
        assert!(r["head"]["blob"].is_string());
    }
    assert_eq!(rows(&first.json).len(), CAPTURED.len() + 2);
    let narrow = row(&first.json, &key("chromatic-params--responsive", "375px"));
    let wide = row(&first.json, &key("chromatic-params--responsive", "1200px"));
    assert_eq!(narrow["head"]["width"], 375);
    assert_eq!(wide["head"]["width"], 1200);
    let pixels =
        |story: &str, mode: &str| row(&first.json, &key(story, mode))["head"]["pixels"].clone();
    for mode in ["en", "fr"] {
        assert_eq!(
            pixels("globals--locale", mode),
            pixels("globals--locale-expected", mode),
            "{framework} play() must run after the {mode} globals apply"
        );
    }
    assert_ne!(
        pixels("globals--locale", "en"),
        pixels("globals--locale", "fr")
    );
    full.assert_fsck_clean();

    let sd = GitlessWorkdir::new();
    let accepted = sd.capture(&storybook, &["--skip", "broken--throws", "--accept"]);
    assert_eq!(accepted.code, 0, "{}", accepted.json);
    assert_eq!(accepted.json["status"], "accepted");

    let mut previous = accepted.json["build"].clone();
    for attempt in 1..=2 {
        let again = sd.capture(&storybook, &["--skip", "broken--throws"]);
        assert_eq!(again.code, 0, "{framework} rerun {attempt}: {}", again.json);
        assert_eq!(again.json["status"], "passed");
        assert_eq!(again.json["baseline"], previous);
        previous = again.json["build"].clone();
        for (story, mode) in CAPTURED {
            let r = row(&again.json, &key(story, mode));
            assert_eq!(
                kind(r),
                "unchanged",
                "{framework} rerun {attempt} {story}@{mode}: {r}"
            );
            assert_eq!(r["hot_mismatch"], false, "{r}");
        }
        assert_eq!(
            kind(row(
                &again.json,
                &key("chromatic-params--disabled", "default")
            )),
            "skipped"
        );
        assert_eq!(rows(&again.json).len(), CAPTURED.len() + 1);
    }
    sd.assert_fsck_clean();
}

#[test]
fn react_parity() {
    framework_parity("react");
}

#[test]
fn vue_parity() {
    framework_parity("vue");
}

#[test]
fn solid_parity() {
    framework_parity("solid");
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn recolor_primary_button(storybook: &Path) {
    const RULE: &str = ".sd-button--primary{";
    let mut changed = 0;
    for entry in std::fs::read_dir(storybook.join("assets")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "css") {
            continue;
        }
        let css = std::fs::read_to_string(&path).unwrap();
        let Some(start) = css.find(RULE) else {
            continue;
        };
        let end = start + css[start..].find('}').unwrap();
        let rule = css[start..end].replace("#1d4ed8", "#b91c1c");
        std::fs::write(&path, format!("{}{rule}{}", &css[..start], &css[end..])).unwrap();
        changed += 1;
    }
    assert_eq!(changed, 1, "expected one stylesheet with {RULE}");
}

fn blob_exists(store: &Path, blob: &Value) -> bool {
    let hex = blob.as_str().unwrap();
    store
        .join(format!("blobs/{}/{hex}.png", &hex[..2]))
        .is_file()
}

#[test]
fn regression_review_loop() {
    let _serial = ONE_CHROMIUM_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(original) = storybook("react") else {
        return;
    };
    let sd = GitlessWorkdir::new();
    let storybook = sd.path().join("storybook-static");
    copy_dir(&original, &storybook);
    let skip = ["--skip", "broken--throws"];
    let primary = key("button--primary", "default");

    let baseline = sd.capture(&storybook, &["--skip", "broken--throws", "--accept"]);
    assert_eq!(baseline.code, 0, "{}", baseline.json);
    let original_blob = row(&baseline.json, &primary)["head"]["blob"].clone();

    recolor_primary_button(&storybook);
    let changed = sd.capture(&storybook, &skip);
    assert_eq!(changed.code, 1, "{}", changed.json);
    assert_eq!(changed.json["status"], "pending");
    let r = row(&changed.json, &primary);
    assert_eq!(kind(r), "changed", "{r}");
    let stats = &r["verdict"];
    assert!(stats["diff_pixels"].as_u64().unwrap() > 0, "{stats}");
    assert!(stats["bbox"].is_object(), "{stats}");
    assert!(!stats["regions"].as_array().unwrap().is_empty(), "{stats}");
    let store = sd.path().join("store");
    for artifact in ["overlay", "mask"] {
        assert!(
            blob_exists(&store, &stats[artifact]),
            "{artifact} blob missing"
        );
    }
    assert!(blob_exists(&store, &r["head"]["blob"]));
    assert_eq!(r["baseline"]["blob"], original_blob);
    assert_eq!(
        kind(row(&changed.json, &key("button--secondary", "default"))),
        "unchanged"
    );

    let rejected = sd.run(&[
        "review", "reject", "--build", "latest", "--store", "store", "--key", &primary, "--json",
    ]);
    assert_eq!(rejected.json["status"], "rejected", "{}", rejected.json);
    assert_eq!(rejected.code, 1);
    let shown = sd.run(&["show", "--store", "store", "--json"]);
    assert_eq!(shown.json["status"], "rejected");

    let still = sd.capture(&storybook, &skip);
    assert_eq!(still.code, 1, "{}", still.json);
    let r = row(&still.json, &primary);
    assert_eq!(
        kind(r),
        "changed",
        "a rejected change must not become the baseline: {r}"
    );
    assert_eq!(r["baseline"]["blob"], original_blob);

    let accepted = sd.run(&[
        "review", "accept", "--build", "latest", "--store", "store", "--all", "--json",
    ]);
    assert_eq!(accepted.json["status"], "accepted", "{}", accepted.json);
    assert_eq!(accepted.code, 0);

    let passed = sd.capture(&storybook, &skip);
    assert_eq!(passed.code, 0, "{}", passed.json);
    assert_eq!(passed.json["status"], "passed");
    let r = row(&passed.json, &primary);
    assert_eq!(kind(r), "unchanged", "{r}");
    assert_ne!(r["baseline"]["blob"], original_blob);
    sd.assert_fsck_clean();
}

#[test]
fn filtered_runs_keep_untouched_baselines() {
    let _serial = ONE_CHROMIUM_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(storybook) = storybook("vue") else {
        return;
    };
    let sd = GitlessWorkdir::new();
    assert_eq!(
        sd.capture(&storybook, &["--skip", "broken--throws", "--accept"])
            .code,
        0
    );
    let partial = sd.capture(&storybook, &["--only", "button--*"]);
    assert_eq!(partial.code, 0, "{}", partial.json);
    for r in rows(&partial.json) {
        let k = r["key"].as_str().unwrap();
        if k.starts_with("button--") {
            assert_eq!(kind(r), "unchanged", "{r}");
        } else if k.starts_with("chromatic-params--disabled") {
            continue;
        } else {
            assert_eq!(r["verdict"]["reason"], "filtered", "{r}");
            assert!(r["baseline"]["blob"].is_string(), "{r}");
        }
    }
    let full = sd.capture(&storybook, &["--skip", "broken--throws"]);
    assert_eq!(full.code, 0, "{}", full.json);
    for (story, mode) in CAPTURED {
        assert_eq!(kind(row(&full.json, &key(story, mode))), "unchanged");
    }
    sd.assert_fsck_clean();
}

#[test]
fn sharded_build_matches_unsharded_run() {
    let _serial = ONE_CHROMIUM_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(storybook) = storybook("solid") else {
        return;
    };
    let sb = storybook.to_str().unwrap();
    let reference = GitlessWorkdir::new().capture(&storybook, &["--skip", "broken--throws"]);
    assert_eq!(reference.code, 1, "all new and pending: {}", reference.json);

    let sd = GitlessWorkdir::new();
    let created = sd.run(&[
        "build",
        "create",
        "--storybook",
        sb,
        "--store",
        "store",
        "--shards",
        "2",
        "--branch",
        "main",
        "--skip",
        "broken--throws",
        "--json",
    ]);
    let id = created.json["id"].as_str().unwrap().to_owned();
    assert_eq!(created.json["shard_count"], 2);

    let pending = sd.run(&["finalize", &id, "--store", "store", "--json"]);
    assert_eq!(pending.json["status"], "incomplete");
    assert_eq!(
        pending.json["summary"]["missing_shards"],
        serde_json::json!([0, 1])
    );

    let other_filter = sd.capture(
        &storybook,
        &["--only", "button--*", "--build", &id, "--shard", "0/2"],
    );
    assert_eq!(other_filter.code, 3, "shards inherit the build's filter");

    let mut shard_keys = Vec::new();
    for shard in ["0/2", "1/2"] {
        let ran = sd.capture(&storybook, &["--build", &id, "--shard", shard]);
        assert_eq!(ran.json["build"], id.as_str());
        assert!(ran.json["summary"].is_null());
        assert!(!rows(&ran.json).is_empty(), "shard {shard} ran nothing");
        shard_keys.extend(keys(&ran.json));
    }
    let again = sd.run(&[
        "run",
        "--storybook",
        sb,
        "--store",
        "store",
        "--build",
        &id,
        "--shard",
        "0/2",
        "--json",
    ]);
    assert_eq!(again.code, 3, "a shard runs once");

    let done = sd.run(&["finalize", &id, "--store", "store", "--json"]);
    assert_eq!(done.json["status"], "pending", "{}", done.json);
    assert_eq!(done.code, 1);
    assert_eq!(
        done.json["summary"]["counts"]["total"],
        rows(&reference.json).len()
    );
    let shown = sd.run(&["show", &id, "--store", "store", "--all-rows", "--json"]);
    let mut shown_keys = keys(&shown.json);
    shown_keys.sort();
    shard_keys.sort();
    assert_eq!(shown_keys, shard_keys);
    assert_eq!(keys(&shown.json), keys(&reference.json));
    sd.assert_fsck_clean();
}

#[test]
fn shards_refuse_a_different_storybook_and_incomplete_builds_refuse_review_all() {
    let _serial = ONE_CHROMIUM_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(original) = storybook("react") else {
        return;
    };
    let sd = GitlessWorkdir::new();
    let storybook = sd.path().join("storybook-static");
    copy_dir(&original, &storybook);
    let created = sd.run(&[
        "build",
        "create",
        "--storybook",
        storybook.to_str().unwrap(),
        "--store",
        "store",
        "--shards",
        "2",
        "--branch",
        "main",
        "--json",
    ]);
    assert_eq!(created.code, 0, "{}", created.stderr);
    let id = created.json["id"].as_str().unwrap().to_owned();

    let review_all = sd.run(&[
        "review", "accept", "--build", &id, "--store", "store", "--all", "--json",
    ]);
    assert_eq!(review_all.code, 3, "{}", review_all.stderr);
    assert!(
        review_all.stderr.contains("incomplete build"),
        "{}",
        review_all.stderr
    );

    let index_path = storybook.join("index.json");
    let mut index: Value =
        serde_json::from_str(&std::fs::read_to_string(&index_path).unwrap()).unwrap();
    let removed = index["entries"]
        .as_object_mut()
        .unwrap()
        .remove("button--secondary");
    assert!(removed.is_some(), "the fixture index has button--secondary");
    std::fs::write(&index_path, index.to_string()).unwrap();
    let drifted = sd.capture(&storybook, &["--build", &id, "--shard", "0/2"]);
    assert_eq!(drifted.code, 3, "{}", drifted.stderr);
    assert!(
        drifted.stderr.contains("stories differ"),
        "{}",
        drifted.stderr
    );
    let status = sd.run(&["finalize", &id, "--store", "store", "--json"]);
    assert_eq!(
        status.json["summary"]["missing_shards"],
        serde_json::json!([0, 1]),
        "the refused shard wrote nothing"
    );
}

#[test]
fn every_framework_lists_the_same_stories() {
    let lists: Vec<Vec<String>> = FRAMEWORKS
        .iter()
        .filter_map(|fw| storybook(fw))
        .map(|sb| {
            let out = GitlessWorkdir::new().run(&[
                "stories",
                "--storybook",
                sb.to_str().unwrap(),
                "--json",
            ]);
            assert_eq!(out.code, 0);
            out.json["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["id"].as_str().unwrap().to_owned())
                .collect()
        })
        .collect();
    for list in &lists {
        assert_eq!(list.len(), 11, "{list:?}");
        assert_eq!(list, &lists[0]);
    }
}
