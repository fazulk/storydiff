use serde::{Deserialize, Serialize};

use crate::config::DiffOptions;
use crate::id::{BlobId, CompareConfigHash, PixelHash, SnapshotKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// A stored PNG and the identity of its decoded pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImageRef {
    pub blob: BlobId,
    pub pixels: PixelHash,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavKind {
    Hot,
    Cold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapturePhase {
    Navigate,
    Render,
    Play,
    Settle,
    Screenshot,
    Timeout,
    Browser,
}

impl CapturePhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Navigate => "navigate",
            Self::Render => "render",
            Self::Play => "play",
            Self::Settle => "settle",
            Self::Screenshot => "screenshot",
            Self::Timeout => "timeout",
            Self::Browser => "browser",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureError {
    pub phase: CapturePhase,
    pub nav: NavKind,
    pub message: String,
}

/// The cheapest comparison tier that proved two images equivalent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchTier {
    FileHash,
    PixelHash,
    WithinTolerance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DimensionChange {
    pub base_width: u32,
    pub base_height: u32,
    pub head_width: u32,
    pub head_height: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffStats {
    pub diff_pixels: u64,
    pub aa_pixels: u64,
    pub sub_threshold_pixels: u64,
    pub ignored_pixels: u64,
    pub overflow_pixels: u64,
    pub total_pixels: u64,
    pub diff_ratio: f64,
    pub max_delta: f64,
    pub bbox: Option<Rect>,
    pub regions: Vec<Rect>,
    pub size_changed: bool,
    pub dimension_change: Option<DimensionChange>,
    pub overlay: Option<BlobId>,
    pub mask: Option<BlobId>,
}

/// Cached comparison at `diffs/<base>-<head>-<config_hash>/result.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffRecord {
    pub schema: u32,
    pub base: PixelHash,
    pub head: PixelHash,
    pub config_hash: CompareConfigHash,
    pub options: DiffOptions,
    pub stats: DiffStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    Disabled,
    ModeDisabled,
    /// Left out of a partial run by `--only`, `--skip`, or tag filters; the baseline carries forward.
    Filtered,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Verdict {
    Unchanged { tier: MatchTier },
    Changed(DiffStats),
    New,
    Removed,
    Errored(CaptureError),
    Skipped { reason: SkipReason },
}

impl Verdict {
    pub fn needs_review(&self) -> bool {
        matches!(self, Self::Changed(_) | Self::New | Self::Removed)
    }
}

/// One row of a build: what was captured for a key and how it compared to its baseline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotResult {
    pub key: SnapshotKey,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub name: String,
    pub import_path: String,
    pub verdict: Verdict,
    pub baseline: Option<ImageRef>,
    pub head: Option<ImageRef>,
    #[serde(default)]
    pub ignore_rects: Vec<Rect>,
    /// Ignore rects captured with `baseline`, carried forward when this row keeps that image.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub baseline_ignore_rects: Vec<Rect>,
    #[serde(default)]
    pub hot_mismatch: bool,
    #[serde(default)]
    pub unstable: bool,
    #[serde(default)]
    pub truncated: bool,
    pub capture_ms: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::Digest;

    #[test]
    fn phase_names_match_their_json() {
        use CapturePhase::*;
        for phase in [Navigate, Render, Play, Settle, Screenshot, Timeout, Browser] {
            assert_eq!(serde_json::to_value(phase).unwrap(), phase.as_str());
        }
    }

    fn stats() -> DiffStats {
        DiffStats {
            diff_pixels: 12,
            aa_pixels: 3,
            sub_threshold_pixels: 40,
            ignored_pixels: 0,
            overflow_pixels: 0,
            total_pixels: 1_080_000,
            diff_ratio: 12.0 / 1_080_000.0,
            max_delta: 0.42,
            bbox: Some(Rect {
                x: 10,
                y: 20,
                width: 4,
                height: 3,
            }),
            regions: vec![Rect {
                x: 0,
                y: 0,
                width: 32,
                height: 32,
            }],
            size_changed: false,
            dimension_change: None,
            overlay: Some(BlobId(Digest::from_bytes([9; 32]))),
            mask: None,
        }
    }

    #[test]
    fn verdict_json_is_tagged_and_round_trips() {
        let cases = [
            Verdict::Unchanged {
                tier: MatchTier::PixelHash,
            },
            Verdict::Changed(stats()),
            Verdict::New,
            Verdict::Removed,
            Verdict::Errored(CaptureError {
                phase: CapturePhase::Play,
                nav: NavKind::Cold,
                message: "play function threw".into(),
            }),
            Verdict::Skipped {
                reason: SkipReason::Disabled,
            },
        ];
        for v in cases {
            let json = serde_json::to_value(&v).unwrap();
            assert!(json["kind"].is_string(), "{json}");
            assert_eq!(serde_json::from_value::<Verdict>(json).unwrap(), v);
        }
        assert_eq!(
            serde_json::to_value(Verdict::Unchanged {
                tier: MatchTier::FileHash
            })
            .unwrap(),
            serde_json::json!({"kind": "unchanged", "tier": "file_hash"})
        );
    }

    #[test]
    fn diff_record_round_trips() {
        let record = DiffRecord {
            schema: crate::SCHEMA_VERSION,
            base: PixelHash(Digest::from_bytes([1; 32])),
            head: PixelHash(Digest::from_bytes([2; 32])),
            config_hash: DiffOptions::default().config_hash(),
            options: DiffOptions::default(),
            stats: DiffStats {
                size_changed: true,
                dimension_change: Some(DimensionChange {
                    base_width: 10,
                    base_height: 10,
                    head_width: 10,
                    head_height: 12,
                }),
                ..stats()
            },
        };
        let json = serde_json::to_string(&record).unwrap();
        assert_eq!(serde_json::from_str::<DiffRecord>(&json).unwrap(), record);
    }

    #[test]
    fn tolerance_respects_size_and_limits() {
        let opts = DiffOptions {
            max_diff_pixels: Some(12),
            max_diff_ratio: Some(0.001),
            ..DiffOptions::default()
        };
        assert!(opts.tolerates(&stats()));
        assert!(!DiffOptions::default().tolerates(&stats()));
        let pixels_only = DiffOptions {
            max_diff_pixels: Some(12),
            ..DiffOptions::default()
        };
        assert!(pixels_only.tolerates(&stats()));
        assert!(!pixels_only.tolerates(&DiffStats {
            diff_pixels: 13,
            ..stats()
        }));
        let ratio_only = DiffOptions {
            max_diff_ratio: Some(0.001),
            ..DiffOptions::default()
        };
        assert!(ratio_only.tolerates(&stats()));
        let both_must_hold = DiffOptions {
            max_diff_pixels: Some(11),
            max_diff_ratio: Some(0.001),
            ..DiffOptions::default()
        };
        assert!(!both_must_hold.tolerates(&stats()));
        assert!(!opts.tolerates(&DiffStats {
            size_changed: true,
            ..stats()
        }));
    }
}
