use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value};
use storydiff_core::{
    MediaEmulation, MediaType, Mode, ModeName, RunDefaults, SkipReason, SnapshotSpec, StoryEntry,
    Viewport,
};

/// Story parameters as reported by `window.__storydiff.loadStoryMeta`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct StoryMeta {
    #[serde(default)]
    pub parameters: MetaParameters,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct MetaParameters {
    #[serde(default)]
    pub chromatic: Option<Value>,
    #[serde(default)]
    pub storydiff: Option<Value>,
    #[serde(default)]
    pub viewport: Option<Value>,
}

/// What to capture for one story: nothing (with a reason) or one spec per enabled mode.
#[derive(Debug, Clone, PartialEq)]
pub struct StoryPlan {
    pub skipped: Option<SkipReason>,
    pub specs: Vec<SnapshotSpec>,
}

const RESERVED_MODE_KEYS: [&str; 6] = [
    "viewport",
    "disable",
    "globals",
    "forcedColors",
    "prefersReducedMotion",
    "media",
];

/// Merges `defaults -> parameters.chromatic -> parameters.storydiff` into snapshot specs.
pub fn resolve_plan(story: &StoryEntry, defaults: &RunDefaults, meta: &StoryMeta) -> StoryPlan {
    let params = merged(&meta.parameters);
    if flag(&params, "disableSnapshot") == Some(true) || flag(&params, "disable") == Some(true) {
        return StoryPlan {
            skipped: Some(SkipReason::Disabled),
            specs: Vec::new(),
        };
    }

    let mut capture = defaults.capture.clone();
    if let Some(ms) = millis(&params, "delay") {
        capture.delay_ms = ms;
    }
    if let Some(ms) = millis(&params, "timeout") {
        capture.timeout_ms = ms;
    }
    for (key, field) in [
        ("pauseAnimationAtEnd", &mut capture.pause_animation_at_end),
        ("cropToViewport", &mut capture.crop_to_viewport),
        ("isolate", &mut capture.isolate),
        ("waitForAriaBusy", &mut capture.wait_for_aria_busy),
    ] {
        if let Some(value) = flag(&params, key) {
            *field = value;
        }
    }
    if let Some(Value::Array(selectors)) = params.get("ignoreSelectors") {
        capture.ignore_selectors.extend(
            selectors
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
    }

    let mut diff = defaults.diff;
    let threshold = params.get("diffThreshold").and_then(Value::as_f64);
    if let Some(threshold) = threshold.filter(|t| (0.0..=1.0).contains(t)) {
        diff.threshold = threshold;
    }
    if let Some(include_aa) = flag(&params, "diffIncludeAntiAliasing") {
        diff.include_aa = include_aa;
    }
    if let Some(max) = params.get("maxDiffPixels").and_then(Value::as_u64) {
        diff.max_diff_pixels = Some(max);
    }

    let media = media_from(&params, MediaEmulation::default());
    let named_viewports = meta.parameters.viewport.as_ref();
    let modes = resolve_modes(&params, named_viewports, defaults.viewport, media);
    if modes.is_empty() {
        return StoryPlan {
            skipped: Some(SkipReason::ModeDisabled),
            specs: Vec::new(),
        };
    }
    StoryPlan {
        skipped: None,
        specs: modes
            .into_iter()
            .map(|mode| SnapshotSpec {
                story: story.clone(),
                mode,
                browser: defaults.browser,
                capture: capture.clone(),
                diff,
            })
            .collect(),
    }
}

fn merged(parameters: &MetaParameters) -> Map<String, Value> {
    let mut out = Map::new();
    for layer in [&parameters.chromatic, &parameters.storydiff] {
        if let Some(Value::Object(layer)) = layer {
            out.extend(layer.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
    }
    out
}

fn flag(params: &Map<String, Value>, key: &str) -> Option<bool> {
    params.get(key).and_then(Value::as_bool)
}

fn millis(params: &Map<String, Value>, key: &str) -> Option<u32> {
    let ms = params.get(key)?.as_f64()?;
    (ms >= 0.0).then(|| ms.round().min(f64::from(u32::MAX)) as u32)
}

fn resolve_modes(
    params: &Map<String, Value>,
    named_viewports: Option<&Value>,
    default_viewport: Viewport,
    media: MediaEmulation,
) -> Vec<Mode> {
    if let Some(modes) = params
        .get("modes")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
    {
        let mut resolved: Vec<Mode> = modes
            .iter()
            .filter_map(|(name, config)| {
                let config = config.as_object().cloned().unwrap_or_default();
                if config.get("disable").and_then(Value::as_bool) == Some(true) {
                    return None;
                }
                let viewport = config.get("viewport").map_or(default_viewport, |v| {
                    resolve_viewport(v, named_viewports, default_viewport)
                });
                let mut globals: BTreeMap<String, Value> = config
                    .iter()
                    .filter(|(k, _)| !RESERVED_MODE_KEYS.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                if let Some(Value::Object(explicit)) = config.get("globals") {
                    globals.extend(explicit.iter().map(|(k, v)| (k.clone(), v.clone())));
                }
                Some(Mode {
                    name: sanitized_mode_name(name),
                    viewport,
                    globals,
                    media: media_from(&config, media),
                })
            })
            .collect();
        resolved.sort_by(|a, b| a.name.cmp(&b.name));
        resolved.dedup_by(|later, kept| {
            let duplicate = later.name == kept.name;
            if duplicate {
                tracing::warn!(mode = %kept.name, "two modes share a name after sanitizing; keeping one");
            }
            duplicate
        });
        return resolved;
    }
    if let Some(widths) = params
        .get("viewports")
        .and_then(Value::as_array)
        .filter(|w| !w.is_empty())
    {
        let mut modes: Vec<Mode> = widths
            .iter()
            .filter_map(Value::as_u64)
            .filter_map(|w| u32::try_from(w).ok().filter(|w| *w > 0))
            .map(|width| Mode {
                name: sanitized_mode_name(&format!("{width}px")),
                viewport: Viewport {
                    width,
                    ..default_viewport
                },
                globals: BTreeMap::new(),
                media,
            })
            .collect();
        modes.sort_by_key(|m| m.viewport.width);
        modes.dedup_by_key(|m| m.viewport.width);
        if !modes.is_empty() {
            return modes;
        }
    }
    vec![Mode {
        name: ModeName::default(),
        viewport: default_viewport,
        globals: BTreeMap::new(),
        media,
    }]
}

fn resolve_viewport(value: &Value, named: Option<&Value>, default: Viewport) -> Viewport {
    match value {
        Value::Number(_) => Viewport {
            width: px(value).unwrap_or(default.width),
            ..default
        },
        Value::Object(dims) => Viewport {
            width: dims.get("width").and_then(px).unwrap_or(default.width),
            height: dims.get("height").and_then(px).unwrap_or(default.height),
            ..default
        },
        Value::String(name) => named
            .and_then(|n| n.get("viewports").or_else(|| n.get("options")))
            .and_then(|table| table.get(name))
            .and_then(|entry| entry.get("styles"))
            .map(|styles| resolve_viewport(styles, None, default))
            .or_else(|| px(value).map(|width| Viewport { width, ..default }))
            .unwrap_or(default),
        _ => default,
    }
}

fn px(value: &Value) -> Option<u32> {
    let n = match value {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().trim_end_matches("px").trim().parse().ok()?,
        _ => return None,
    };
    (n >= 1.0 && n <= f64::from(u32::MAX)).then(|| n.round() as u32)
}

fn media_from(params: &Map<String, Value>, base: MediaEmulation) -> MediaEmulation {
    let active = |key: &str, on: &str| match params.get(key) {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) => Some(s == on),
        _ => None,
    };
    MediaEmulation {
        media: match params.get("media").and_then(Value::as_str) {
            Some("print") => MediaType::Print,
            Some(_) => MediaType::Screen,
            None => base.media,
        },
        forced_colors: active("forcedColors", "active").unwrap_or(base.forced_colors),
        prefers_reduced_motion: active("prefersReducedMotion", "reduce")
            .unwrap_or(base.prefers_reduced_motion),
    }
}

fn sanitized_mode_name(raw: &str) -> ModeName {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c == '@' || c == '/' || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    cleaned.parse().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use storydiff_core::DiffOptions;

    use super::*;

    fn story() -> StoryEntry {
        StoryEntry {
            id: "button--primary".parse().unwrap(),
            title: "Button".into(),
            name: "Primary".into(),
            import_path: "./Button.stories.tsx".into(),
            tags: vec![],
        }
    }

    fn plan(parameters: Value) -> StoryPlan {
        let meta: StoryMeta = serde_json::from_value(json!({ "parameters": parameters })).unwrap();
        resolve_plan(&story(), &RunDefaults::default(), &meta)
    }

    fn names(plan: &StoryPlan) -> Vec<&str> {
        plan.specs.iter().map(|s| s.mode.name.as_str()).collect()
    }

    #[test]
    fn no_parameters_yield_one_default_spec() {
        let plan = plan(json!({}));
        assert_eq!(plan.skipped, None);
        assert_eq!(names(&plan), ["default"]);
        let spec = &plan.specs[0];
        assert_eq!(spec.mode.viewport, Viewport::default());
        assert_eq!(spec.diff, DiffOptions::default());
        assert_eq!(spec.story, story());
    }

    #[test]
    fn disable_snapshot_from_either_namespace_skips() {
        for params in [
            json!({ "chromatic": { "disableSnapshot": true } }),
            json!({ "storydiff": { "disable": true } }),
        ] {
            let plan = plan(params);
            assert_eq!(plan.skipped, Some(SkipReason::Disabled));
            assert!(plan.specs.is_empty());
        }
        let reenabled = plan(json!({
            "chromatic": { "disableSnapshot": true },
            "storydiff": { "disableSnapshot": false }
        }));
        assert_eq!(reenabled.skipped, None);
    }

    #[test]
    fn storydiff_overrides_chromatic_keys() {
        let plan = plan(json!({
            "chromatic": { "diffThreshold": 0.2, "delay": 300, "diffIncludeAntiAliasing": true, "pauseAnimationAtEnd": false },
            "storydiff": { "diffThreshold": 0.05, "maxDiffPixels": 12, "isolate": true, "timeout": 4000, "waitForAriaBusy": true, "ignoreSelectors": [".clock"] }
        }));
        let spec = &plan.specs[0];
        assert_eq!(spec.diff.threshold, 0.05);
        assert!(spec.diff.include_aa);
        assert_eq!(spec.diff.max_diff_pixels, Some(12));
        assert_eq!(spec.capture.delay_ms, 300);
        assert_eq!(spec.capture.timeout_ms, 4000);
        assert!(!spec.capture.pause_animation_at_end);
        assert!(spec.capture.isolate);
        assert!(spec.capture.wait_for_aria_busy);
        assert_eq!(spec.capture.ignore_selectors, [".clock"]);
    }

    #[test]
    fn out_of_range_threshold_keeps_default() {
        let plan = plan(json!({ "chromatic": { "diffThreshold": 7 } }));
        assert_eq!(plan.specs[0].diff.threshold, 0.063);
    }

    #[test]
    fn viewports_become_width_modes() {
        let plan = plan(json!({ "chromatic": { "viewports": [1200, 320, 320] } }));
        assert_eq!(names(&plan), ["320px", "1200px"]);
        assert_eq!(
            plan.specs[0].mode.viewport,
            Viewport {
                width: 320,
                height: 900,
                dpr_x100: 100
            }
        );
    }

    #[test]
    fn modes_resolve_viewports_globals_media_and_disable() {
        let plan = plan(json!({
            "chromatic": {
                "viewports": [320],
                "modes": {
                    "dark mobile": { "viewport": "small", "theme": "dark", "colorScheme": "dark" },
                    "desktop": { "viewport": { "width": 1440, "height": "1000px" }, "globals": { "locale": "fr" } },
                    "print/a4": { "viewport": 800, "media": "print", "forcedColors": "active", "prefersReducedMotion": "reduce" },
                    "legacy": { "disable": true }
                }
            },
            "viewport": { "viewports": { "small": { "name": "Small", "styles": { "width": "375px", "height": "667px" } } } }
        }));
        assert_eq!(plan.skipped, None);
        assert_eq!(names(&plan), ["dark mobile", "desktop", "print-a4"]);

        let dark = &plan.specs[0].mode;
        assert_eq!((dark.viewport.width, dark.viewport.height), (375, 667));
        assert_eq!(
            dark.globals,
            BTreeMap::from([
                ("colorScheme".to_owned(), json!("dark")),
                ("theme".to_owned(), json!("dark")),
            ])
        );
        assert_eq!(dark.media, MediaEmulation::default());

        let desktop = &plan.specs[1].mode;
        assert_eq!(
            (desktop.viewport.width, desktop.viewport.height),
            (1440, 1000)
        );
        assert_eq!(
            desktop.globals,
            BTreeMap::from([("locale".to_owned(), json!("fr"))])
        );

        let print = &plan.specs[2].mode;
        assert_eq!(print.viewport.width, 800);
        assert_eq!(
            print.media,
            MediaEmulation {
                media: MediaType::Print,
                forced_colors: true,
                prefers_reduced_motion: true
            }
        );
    }

    #[test]
    fn story_level_media_applies_to_every_mode() {
        let plan = plan(json!({ "chromatic": {
            "forcedColors": "active",
            "modes": { "a": {}, "b": { "forcedColors": "none" } }
        } }));
        assert!(plan.specs[0].mode.media.forced_colors);
        assert!(!plan.specs[1].mode.media.forced_colors);
    }

    #[test]
    fn modes_that_sanitize_alike_are_deduplicated() {
        let plan = plan(json!({ "chromatic": { "modes": { "print/a4": {}, "print@a4": {} } } }));
        assert_eq!(names(&plan), ["print-a4"]);
    }

    #[test]
    fn all_modes_disabled_skips_story() {
        let plan = plan(json!({ "chromatic": { "modes": { "a": { "disable": true } } } }));
        assert_eq!(plan.skipped, Some(SkipReason::ModeDisabled));
        assert!(plan.specs.is_empty());
    }
}
