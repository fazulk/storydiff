use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::id::{Browser, CompareConfigHash, ModeName, SnapshotKey};
use crate::result::DiffStats;
use crate::storybook::StoryEntry;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    pub dpr_x100: u16,
}

impl Viewport {
    pub fn dpr_f64(self) -> f64 {
        f64::from(self.dpr_x100) / 100.0
    }
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            width: 1200,
            height: 900,
            dpr_x100: 100,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaType {
    #[default]
    Screen,
    Print,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaEmulation {
    pub media: MediaType,
    pub forced_colors: bool,
    pub prefers_reduced_motion: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Mode {
    pub name: ModeName,
    pub viewport: Viewport,
    #[serde(default)]
    pub globals: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub media: MediaEmulation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureOptions {
    pub wait_for_aria_busy: bool,
    pub isolate: bool,
    pub timeout_ms: u32,
    pub delay_ms: u32,
    pub network_idle_ms: u32,
    pub pause_animation_at_end: bool,
    pub crop_to_viewport: bool,
    pub ignore_selectors: Vec<String>,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            wait_for_aria_busy: false,
            isolate: false,
            timeout_ms: 15_000,
            delay_ms: 0,
            network_idle_ms: 50,
            pause_animation_at_end: true,
            crop_to_viewport: false,
            ignore_selectors: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorMetric {
    #[default]
    Yiq,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffOptions {
    pub threshold: f64,
    pub include_aa: bool,
    pub max_diff_pixels: u64,
    pub max_diff_ratio: f64,
    pub metric: ColorMetric,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            threshold: 0.063,
            include_aa: false,
            max_diff_pixels: 0,
            max_diff_ratio: 0.0,
            metric: ColorMetric::Yiq,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum ConfigError {
    #[error("{field} must be within 0.0..=1.0, got {value}")]
    OutOfRange { field: &'static str, value: f64 },
}

impl DiffOptions {
    pub fn validate(&self) -> Result<(), ConfigError> {
        for (field, value) in [
            ("threshold", self.threshold),
            ("max_diff_ratio", self.max_diff_ratio),
        ] {
            if !(0.0..=1.0).contains(&value) {
                return Err(ConfigError::OutOfRange { field, value });
            }
        }
        Ok(())
    }

    /// Stable key for the diff cache; `-0.0` and `0.0` hash alike.
    pub fn config_hash(&self) -> CompareConfigHash {
        let canonical = |x: f64| if x == 0.0 { 0.0f64 } else { x }.to_bits().to_le_bytes();
        let metric: u8 = match self.metric {
            ColorMetric::Yiq => 0,
        };
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"sdcfg1");
        hasher.update(&canonical(self.threshold));
        hasher.update(&[u8::from(self.include_aa), metric]);
        hasher.update(&self.max_diff_pixels.to_le_bytes());
        hasher.update(&canonical(self.max_diff_ratio));
        let mut out = [0u8; 16];
        out.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
        CompareConfigHash::from_bytes(out)
    }

    pub fn tolerates(&self, stats: &DiffStats) -> bool {
        !stats.size_changed
            && stats.diff_pixels <= self.max_diff_pixels
            && stats.diff_ratio <= self.max_diff_ratio
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavPolicy {
    #[default]
    Hybrid,
    Cold,
}

/// One snapshot to capture: a story rendered in one mode on one browser.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotSpec {
    pub story: StoryEntry,
    pub mode: Mode,
    pub browser: Browser,
    pub capture: CaptureOptions,
    pub diff: DiffOptions,
}

impl SnapshotSpec {
    pub fn key(&self) -> SnapshotKey {
        SnapshotKey {
            story_id: self.story.id.clone(),
            mode: self.mode.name.clone(),
            browser: self.browser,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunDefaults {
    pub browser: Browser,
    pub viewport: Viewport,
    pub capture: CaptureOptions,
    pub diff: DiffOptions,
    pub nav: NavPolicy,
    pub concurrency: u16,
    pub recycle_every: u32,
}

impl Default for RunDefaults {
    fn default() -> Self {
        Self {
            browser: Browser::Chromium,
            viewport: Viewport::default(),
            capture: CaptureOptions::default(),
            diff: DiffOptions::default(),
            nav: NavPolicy::Hybrid,
            concurrency: 4,
            recycle_every: 50,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_default_and_dpr() {
        let v = Viewport::default();
        assert_eq!((v.width, v.height, v.dpr_x100), (1200, 900, 100));
        assert_eq!(Viewport { dpr_x100: 250, ..v }.dpr_f64(), 2.5);
    }

    #[test]
    fn diff_defaults() {
        let d = DiffOptions::default();
        assert_eq!(d.threshold, 0.063);
        assert!(!d.include_aa);
        assert_eq!((d.max_diff_pixels, d.max_diff_ratio), (0, 0.0));
        assert!(d.validate().is_ok());
        assert!(
            DiffOptions {
                threshold: 1.5,
                ..d
            }
            .validate()
            .is_err()
        );
        assert!(
            DiffOptions {
                max_diff_ratio: f64::NAN,
                ..d
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn config_hash_is_deterministic_and_sensitive() {
        let base = DiffOptions::default();
        assert_eq!(base.config_hash(), DiffOptions::default().config_hash());
        assert_eq!(
            base.config_hash(),
            DiffOptions {
                max_diff_ratio: -0.0,
                ..base
            }
            .config_hash()
        );
        let variants = [
            DiffOptions {
                threshold: 0.1,
                ..base
            },
            DiffOptions {
                include_aa: true,
                ..base
            },
            DiffOptions {
                max_diff_pixels: 1,
                ..base
            },
            DiffOptions {
                max_diff_ratio: 0.01,
                ..base
            },
        ];
        let mut hashes: Vec<_> = variants.iter().map(DiffOptions::config_hash).collect();
        hashes.push(base.config_hash());
        hashes.sort();
        hashes.dedup();
        assert_eq!(hashes.len(), variants.len() + 1);
        assert_eq!(base.config_hash().to_string().len(), 32);
    }

    #[test]
    fn options_fill_defaults_from_partial_json() {
        let capture: CaptureOptions = serde_json::from_str(r#"{"delay_ms": 300}"#).unwrap();
        assert_eq!(capture.delay_ms, 300);
        assert_eq!(capture.timeout_ms, 15_000);
        assert!(capture.pause_animation_at_end);
        let diff: DiffOptions = serde_json::from_str(r#"{"include_aa": true}"#).unwrap();
        assert_eq!(diff.threshold, 0.063);
        let defaults: RunDefaults = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults, RunDefaults::default());
    }

    #[test]
    fn mode_round_trips() {
        let mode = Mode {
            name: "dark".parse().unwrap(),
            viewport: Viewport {
                width: 375,
                height: 667,
                dpr_x100: 200,
            },
            globals: BTreeMap::from([("theme".to_owned(), serde_json::json!("dark"))]),
            media: MediaEmulation {
                media: MediaType::Print,
                forced_colors: true,
                prefers_reduced_motion: true,
            },
        };
        let json = serde_json::to_string(&mode).unwrap();
        assert_eq!(serde_json::from_str::<Mode>(&json).unwrap(), mode);
    }
}
