use std::path::PathBuf;
use std::time::{Duration, Instant};

use storydiff_capture::{
    Browser, BrowserOptions, CaptureInfraError, ShootError, StorybookSource, Worker, discover,
    find_browser,
};
use storydiff_core::{
    CaptureOptions, CapturePhase, FilterConfig, NavKind, Rect, RunDefaults, StoryEntry, Viewport,
};

fn png_size(png: &[u8]) -> (u32, u32) {
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "not a PNG");
    assert_eq!(&png[12..16], b"IHDR");
    let be = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    (be(16), be(20))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn captures_fake_storybook_hot_and_cold() {
    let binary = match find_browser(None) {
        Ok(binary) => binary,
        Err(err) => {
            eprintln!("skipping live browser test: {err}");
            return;
        }
    };
    eprintln!(
        "using {} {} at {}",
        binary.name,
        binary.version,
        binary.path.display()
    );

    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/storybook");
    let storybook = discover(
        &StorybookSource::StaticDir(fixture),
        &FilterConfig::default(),
    )
    .await
    .unwrap();
    let ids: Vec<&str> = storybook
        .index
        .entries
        .iter()
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "example-broken--throws",
            "example-button--primary",
            "example-button--secondary",
            "example-hmr--invalidates",
            "example-locale--played",
            "example-locale--reference",
        ],
        "docs entries and !snapshot stories are filtered out"
    );
    let story = |id: &str| -> &StoryEntry {
        storybook
            .index
            .entries
            .iter()
            .find(|e| e.id.as_str() == id)
            .unwrap()
    };

    let browser = Browser::launch(BrowserOptions {
        binary: Some(binary.path.clone()),
        ..Default::default()
    })
    .await
    .unwrap();
    let defaults = RunDefaults {
        capture: CaptureOptions {
            timeout_ms: 5_000,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut worker = Worker::new(&browser, storybook.base_url.clone(), 50);

    let plan = worker
        .plan_story(story("example-button--primary"), &defaults)
        .await
        .unwrap();
    assert_eq!(plan.skipped, None);
    assert_eq!(plan.specs.len(), 1, "the disabled `dark` mode is left out");
    let primary = &plan.specs[0];
    assert_eq!(
        primary.mode.name.as_str(),
        "desktop",
        "parameters survive the function and cycle in the preview"
    );
    assert_eq!(
        primary.mode.viewport,
        Viewport {
            width: 800,
            height: 600,
            dpr_x100: 100
        }
    );
    assert_eq!(primary.diff.threshold, 0.2);

    let first = worker.shoot_hot(primary).await.unwrap();
    assert_eq!(first.nav, NavKind::Hot);
    assert_eq!(png_size(&first.png), (800, 600));
    assert!(!first.truncated);
    assert_eq!(
        first.ignore_rects,
        [Rect {
            x: 10,
            y: 20,
            width: 50,
            height: 30
        }]
    );

    let started = Instant::now();
    let again = worker.shoot_hot(primary).await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "re-selecting the active story must forceRemount, not hang on storyUnchanged: {:?}",
        started.elapsed()
    );
    assert!(again.png == first.png, "hot re-capture differs");

    let cold = Worker::shoot_cold(&browser, &storybook.base_url, primary, false)
        .await
        .unwrap();
    assert_eq!(cold.nav, NavKind::Cold);
    assert!(cold.png == first.png, "cold capture differs from hot");
    assert_eq!(cold.ignore_rects, first.ignore_rects);

    let broken = worker
        .plan_story(story("example-broken--throws"), &defaults)
        .await
        .unwrap();
    let started = Instant::now();
    let Err(ShootError::Snapshot(err)) = worker.shoot_hot(&broken.specs[0]).await else {
        panic!("a throwing story is a snapshot failure");
    };
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "a throwing story must fail fast, not time out: {:?}",
        started.elapsed()
    );
    assert_eq!(err.phase, CapturePhase::Render, "{err:?}");
    assert_eq!(err.nav, NavKind::Hot);
    assert!(err.message.contains("kaboom"), "{}", err.message);

    let secondary = worker
        .plan_story(story("example-button--secondary"), &defaults)
        .await
        .unwrap();
    let names: Vec<&str> = secondary
        .specs
        .iter()
        .map(|s| s.mode.name.as_str())
        .collect();
    assert_eq!(names, ["dark", "light"]);
    let dark = worker
        .shoot_hot(&secondary.specs[0])
        .await
        .expect("the worker recovers after a failed story");
    let light = worker.shoot_hot(&secondary.specs[1]).await.unwrap();
    assert_eq!(png_size(&dark.png), (1200, 900));
    assert!(dark.ignore_rects.is_empty());
    assert!(dark.png != light.png, "theme global had no effect");
    let dark_cold = Worker::shoot_cold(&browser, &storybook.base_url, &secondary.specs[0], false)
        .await
        .unwrap();
    assert!(
        dark_cold.png == dark.png,
        "cold dark capture differs from hot"
    );
    let light_again = worker.shoot_hot(&secondary.specs[1]).await.unwrap();
    assert!(
        light_again.png == light.png,
        "globals leaked between hot captures"
    );

    let played = worker
        .plan_story(story("example-locale--played"), &defaults)
        .await
        .unwrap();
    let reference = worker
        .plan_story(story("example-locale--reference"), &defaults)
        .await
        .unwrap();
    let modes: Vec<&str> = played.specs.iter().map(|s| s.mode.name.as_str()).collect();
    assert_eq!(modes, ["en", "fr"]);
    let mut expected = Vec::new();
    for spec in &reference.specs {
        expected.push(worker.shoot_hot(spec).await.unwrap().png);
    }
    assert!(expected[0] != expected[1], "locale global had no effect");
    for (spec, expected) in played.specs.iter().zip(&expected) {
        let mode = spec.mode.name.as_str();
        let hot = worker.shoot_hot(spec).await.unwrap();
        assert!(
            hot.png == *expected,
            "hot {mode}: play() must run after switching globals on the same story"
        );
        let cold = Worker::shoot_cold(&browser, &storybook.base_url, spec, false)
            .await
            .unwrap();
        assert!(
            cold.png == *expected,
            "cold {mode}: a dotted global must survive and play() must run with it"
        );
    }

    let hmr = worker
        .plan_story(story("example-hmr--invalidates"), &defaults)
        .await
        .unwrap();
    assert!(matches!(
        worker.shoot_hot(&hmr.specs[0]).await,
        Err(ShootError::Infra(CaptureInfraError::IndexInvalidated))
    ));
    assert!(browser.is_index_invalidated());
    assert!(matches!(
        Worker::shoot_cold(&browser, &storybook.base_url, &hmr.specs[0], false).await,
        Err(ShootError::Infra(CaptureInfraError::IndexInvalidated))
    ));
    assert!(matches!(
        worker.shoot_hot(primary).await,
        Err(ShootError::Infra(CaptureInfraError::IndexInvalidated))
    ));
}
