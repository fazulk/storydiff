use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use storydiff_core::{
    AcceptPolicy, Browser, BuildHeader, BuildId, DiffOptions, EnvFingerprint, GitInfo,
    SCHEMA_VERSION, StorybookInfo,
};

/// Runs the binary with no `GITHUB_*` or `STORYDIFF_STORE` leaking in from a CI runner.
pub fn storydiff(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_storydiff"));
    for var in [
        "GITHUB_REPOSITORY",
        "GITHUB_SHA",
        "GITHUB_TOKEN",
        "GITHUB_API_URL",
        "STORYDIFF_STORE",
    ] {
        command.env_remove(var);
    }
    command.current_dir(dir).args(args).output().unwrap()
}

pub fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "non-JSON stdout ({e}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

pub fn header(
    id: BuildId,
    git: GitInfo,
    baseline: Option<BuildId>,
    shard_count: u32,
    story_count: u32,
) -> BuildHeader {
    BuildHeader {
        schema: SCHEMA_VERSION,
        id,
        created_at: chrono::DateTime::from_timestamp(1_765_000_000, 0).unwrap(),
        git,
        storybook: StorybookInfo {
            source: "./storybook-static".into(),
            index_version: 5,
            story_count,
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
        baseline,
        baseline_reviews: None,
        shard_count,
        diff: DiffOptions::default(),
        accept_policy: AcceptPolicy::default(),
        filter: Default::default(),
    }
}
