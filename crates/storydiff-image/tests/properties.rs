mod common;

use common::contains;
use proptest::prelude::*;
use storydiff_core::{DiffOptions, Rect};
use storydiff_image::{MASK_CHANGED, MASK_OVERFLOW, MAX_REGIONS, RgbaImage, diff_rgba};

const AA_PRONE_PALETTE: [[u8; 4]; 6] = [
    [255, 255, 255, 255],
    [0, 0, 0, 255],
    [128, 128, 128, 255],
    [255, 0, 80, 255],
    [10, 200, 30, 120],
    [0, 0, 0, 0],
];

fn pixels(len: usize) -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(prop::sample::select(&AA_PRONE_PALETTE[..]), len)
        .prop_map(|px| px.concat())
}

fn image(max: u32) -> impl Strategy<Value = RgbaImage> {
    (1..=max, 1..=max).prop_flat_map(|(w, h)| {
        pixels((w * h) as usize).prop_map(move |data| RgbaImage::new(w, h, data).unwrap())
    })
}

fn same_size_pair(max: u32) -> impl Strategy<Value = (RgbaImage, RgbaImage)> {
    (1..=max, 1..=max).prop_flat_map(|(w, h)| {
        let len = (w * h) as usize;
        (pixels(len), pixels(len)).prop_map(move |(a, b)| {
            (
                RgbaImage::new(w, h, a).unwrap(),
                RgbaImage::new(w, h, b).unwrap(),
            )
        })
    })
}

fn opts_strategy() -> impl Strategy<Value = DiffOptions> {
    (0.0..=1.0f64, any::<bool>()).prop_map(|(threshold, include_aa)| DiffOptions {
        threshold,
        include_aa,
        ..DiffOptions::default()
    })
}

proptest! {
    #[test]
    fn identical_images_never_differ(img in image(24), opts in opts_strategy()) {
        let out = diff_rgba(&img, &img, &[], &opts, true);
        let s = out.stats;
        prop_assert_eq!(
            (s.diff_pixels, s.aa_pixels, s.sub_threshold_pixels, s.overflow_pixels),
            (0, 0, 0, 0)
        );
        prop_assert!(s.regions.is_empty() && s.bbox.is_none() && !s.size_changed);
        prop_assert!(out.mask.is_none());
    }

    #[test]
    fn diff_counts_are_symmetric((a, b) in same_size_pair(24), opts in opts_strategy()) {
        let ab = diff_rgba(&a, &b, &[], &opts, false).stats;
        let ba = diff_rgba(&b, &a, &[], &opts, false).stats;
        prop_assert_eq!(ab.diff_pixels, ba.diff_pixels);
        prop_assert_eq!(ab.aa_pixels, ba.aa_pixels);
        prop_assert_eq!(ab.sub_threshold_pixels, ba.sub_threshold_pixels);
        prop_assert_eq!(ab.max_delta, ba.max_delta);
        prop_assert!((0.0..=1.0).contains(&ab.max_delta));
    }

    #[test]
    fn mutations_inside_an_ignore_rect_are_invisible(
        base in image(24),
        rect in (0..24u32, 0..24u32, 1..12u32, 1..12u32),
        edits in prop::collection::vec((any::<u32>(), any::<u32>(), prop::sample::select(&AA_PRONE_PALETTE[..])), 1..40),
        opts in opts_strategy(),
    ) {
        let (rx, ry, rw, rh) = rect;
        let ignore = Rect { x: rx % base.width, y: ry % base.height, width: rw, height: rh };
        let w = ignore.width.min(base.width - ignore.x);
        let h = ignore.height.min(base.height - ignore.y);
        let mut head = base.clone();
        for (ex, ey, color) in edits {
            let (x, y) = (ignore.x + ex % w, ignore.y + ey % h);
            let i = (y * head.width + x) as usize * 4;
            head.data[i..i + 4].copy_from_slice(&color);
        }
        let s = diff_rgba(&base, &head, &[ignore], &opts, false).stats;
        prop_assert_eq!((s.diff_pixels, s.aa_pixels, s.sub_threshold_pixels), (0, 0, 0));
        prop_assert_eq!(s.ignored_pixels, u64::from(w) * u64::from(h));
    }

    #[test]
    fn every_change_lies_in_a_region(
        base in image(48),
        head in image(48),
        opts in opts_strategy(),
    ) {
        let out = diff_rgba(&base, &head, &[], &opts, true);
        prop_assert!(out.stats.regions.len() <= MAX_REGIONS);
        let classes = out.stats.diff_pixels + out.stats.aa_pixels + out.stats.sub_threshold_pixels
            + out.stats.overflow_pixels;
        prop_assert!(classes <= out.stats.total_pixels);
        if let Some(mask) = out.mask {
            for (i, &class) in mask.data.iter().enumerate() {
                if class == MASK_CHANGED || class == MASK_OVERFLOW {
                    let (x, y) = (i as u32 % mask.width, i as u32 / mask.width);
                    prop_assert!(out.stats.regions.iter().any(|r| contains(r, x, y)), "({}, {}) uncovered", x, y);
                    prop_assert!(contains(&out.stats.bbox.unwrap(), x, y));
                }
            }
        } else {
            prop_assert!(out.stats.diff_pixels == 0 && out.stats.overflow_pixels == 0);
        }
    }

    #[test]
    fn scattered_points_merge_under_the_cap(
        points in prop::collection::vec((0..600u32, 0..600u32), 1..300),
    ) {
        let base = RgbaImage::filled(600, 600, [255; 4]).unwrap();
        let mut head = base.clone();
        for &(x, y) in &points {
            let i = (y * 600 + x) as usize * 4;
            head.data[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
        }
        let s = diff_rgba(&base, &head, &[], &DiffOptions { include_aa: true, ..DiffOptions::default() }, false).stats;
        prop_assert!(s.regions.len() <= MAX_REGIONS);
        for (x, y) in points {
            prop_assert!(s.regions.iter().any(|r| contains(r, x, y)), "({}, {}) uncovered", x, y);
        }
    }
}
