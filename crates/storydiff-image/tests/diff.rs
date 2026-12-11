mod common;

use std::cell::Cell;
use std::cmp::Ordering;

use common::{BLACK, GRAY, WHITE, contains, image, rect, set};
use storydiff_core::{DiffOptions, ImageRef, MatchTier};
use storydiff_image::{
    Comparison, ImageError, MASK_AA, MASK_CHANGED, MASK_OVERFLOW, PngLevel, blob_id,
    compare_pair_png, compare_png, decode_png, diff_rgba, encode_png, image_ref,
};

fn opts() -> DiffOptions {
    DiffOptions::default()
}

fn diagonal(edge: [u8; 4]) -> storydiff_image::RgbaImage {
    image(16, 16, move |x, y| match x.cmp(&y) {
        Ordering::Less => BLACK,
        Ordering::Equal => edge,
        Ordering::Greater => WHITE,
    })
}

#[test]
fn threshold_boundary_matches_yiq() {
    let base = image(5, 5, |_, _| [100, 100, 100, 255]);
    let mut below = base.clone();
    set(&mut below, 2, 2, [116, 116, 116, 255]);
    let mut above = base.clone();
    set(&mut above, 2, 2, [117, 117, 117, 255]);

    let s = diff_rgba(&base, &below, &[], &opts(), false).stats;
    assert_eq!((s.diff_pixels, s.sub_threshold_pixels), (0, 1));
    assert!(s.max_delta > 0.0 && s.max_delta <= 0.063, "{}", s.max_delta);

    let s = diff_rgba(&base, &above, &[], &opts(), false).stats;
    assert_eq!((s.diff_pixels, s.sub_threshold_pixels), (1, 0));
    assert!(s.max_delta > 0.063 && s.max_delta <= 1.0, "{}", s.max_delta);
    assert_eq!(s.bbox, Some(rect(2, 2, 1, 1)));
    assert_eq!(s.regions, vec![rect(2, 2, 1, 1)]);
    assert_eq!(s.diff_ratio, 1.0 / 25.0);
}

#[test]
fn transparent_pixels_blend_onto_white() {
    let base = image(3, 3, |_, _| WHITE);
    let mut head = base.clone();
    set(&mut head, 1, 1, [0, 0, 0, 0]);
    let s = diff_rgba(&base, &head, &[], &opts(), false).stats;
    assert_eq!(
        (s.diff_pixels, s.sub_threshold_pixels, s.max_delta),
        (0, 1, 0.0)
    );
}

#[test]
fn antialiased_diagonal_edge_is_suppressed() {
    let out = diff_rgba(&diagonal(WHITE), &diagonal(GRAY), &[], &opts(), true);
    assert_eq!(out.stats.diff_pixels, 0);
    assert_eq!(out.stats.aa_pixels, 16);
    assert!(out.stats.regions.is_empty() && out.stats.bbox.is_none());
    assert!(out.mask.is_none() && out.overlay.is_none());

    let strict = DiffOptions {
        include_aa: true,
        ..opts()
    };
    let s = diff_rgba(&diagonal(WHITE), &diagonal(GRAY), &[], &strict, false).stats;
    assert_eq!((s.diff_pixels, s.aa_pixels), (16, 0));
}

#[test]
fn solid_two_pixel_line_is_a_real_change() {
    let base = image(16, 16, |_, _| WHITE);
    let head = image(16, 16, |x, y| {
        if (4..12).contains(&x) && (7..9).contains(&y) {
            BLACK
        } else {
            WHITE
        }
    });
    let out = diff_rgba(&base, &head, &[], &opts(), true);
    assert_eq!((out.stats.diff_pixels, out.stats.aa_pixels), (16, 0));
    assert_eq!(out.stats.regions, vec![rect(4, 7, 8, 2)]);
    let mask = out.mask.unwrap();
    assert_eq!(mask.data.iter().filter(|&&c| c == MASK_CHANGED).count(), 16);
    let overlay = out.overlay.unwrap();
    assert_eq!(overlay.pixel(5, 7), [0xFF, 0x00, 0x50, 0xFF]);
    assert_eq!(overlay.pixel(0, 0), [255, 255, 255, 255]);
}

#[test]
fn taller_head_overflows_by_one_row() {
    let base = image(20, 20, |_, _| WHITE);
    let head = image(20, 21, |_, _| WHITE);
    let out = diff_rgba(&base, &head, &[], &opts(), true);
    let s = &out.stats;
    assert!(s.size_changed);
    assert_eq!(
        (s.diff_pixels, s.overflow_pixels, s.total_pixels),
        (0, 20, 420)
    );
    let change = s.dimension_change.unwrap();
    assert_eq!(
        (
            change.base_width,
            change.base_height,
            change.head_width,
            change.head_height
        ),
        (20, 20, 20, 21)
    );
    assert_eq!(s.regions, vec![rect(0, 20, 20, 1)]);
    let overlay = out.overlay.unwrap();
    assert_eq!(overlay.pixel(3, 20), [0x29, 0x79, 0xFF, 0xFF]);
    assert!(!opts().tolerates(s));
}

#[test]
fn narrower_head_overflows_on_the_right() {
    let base = image(20, 20, |_, _| WHITE);
    let head = image(10, 20, |_, _| WHITE);
    let out = diff_rgba(&base, &head, &[], &opts(), true);
    assert_eq!(out.stats.overflow_pixels, 200);
    assert_eq!(out.stats.bbox, Some(rect(10, 0, 10, 20)));
    let mask = out.mask.unwrap();
    assert_eq!((mask.width, mask.height), (20, 20));
    assert_eq!(mask.data[19], MASK_OVERFLOW);
    assert_eq!(mask.data[9], 0);
}

#[test]
fn ignore_rects_hide_exactly_their_pixels() {
    let base = image(10, 10, |_, _| WHITE);
    let mut head = base.clone();
    set(&mut head, 5, 5, BLACK);

    let inside = diff_rgba(&base, &head, &[rect(4, 4, 2, 2)], &opts(), true);
    assert_eq!(
        (inside.stats.diff_pixels, inside.stats.ignored_pixels),
        (0, 4)
    );
    assert!(inside.mask.is_none());

    let beside = diff_rgba(&base, &head, &[rect(6, 5, 3, 3)], &opts(), true);
    assert_eq!(beside.stats.diff_pixels, 1);
    let overlay = beside.overlay.unwrap();
    assert_eq!(overlay.pixel(5, 5), [0xFF, 0x00, 0x50, 0xFF]);
    assert_eq!(overlay.pixel(7, 6), [0xB0, 0xB0, 0xB0, 0xFF]);
}

#[test]
fn ignore_rects_merge_and_clip_to_the_canvas() {
    let base = image(10, 4, |_, _| WHITE);
    let head = image(10, 4, |_, _| BLACK);
    let rects = [
        rect(0, 0, 4, 4),
        rect(2, 0, 4, 2),
        rect(8, 3, 100, 100),
        rect(50, 0, 5, 5),
    ];
    let s = diff_rgba(&base, &head, &rects, &opts(), false).stats;
    assert_eq!(s.ignored_pixels, 16 + 2 * 2 + 2);
    assert_eq!(s.diff_pixels, 40 - s.ignored_pixels);
}

#[test]
fn ignore_rects_never_hide_resize_overflow() {
    let base = image(20, 20, |_, _| WHITE);
    let head = image(20, 22, |_, _| WHITE);
    let out = diff_rgba(&base, &head, &[rect(0, 15, 20, 10)], &opts(), true);
    let s = &out.stats;
    assert_eq!(
        (s.diff_pixels, s.ignored_pixels, s.overflow_pixels),
        (0, 20 * 5, 20 * 2)
    );
    assert_eq!(s.bbox, Some(rect(0, 20, 20, 2)));
    assert_eq!(s.regions, vec![rect(0, 20, 20, 2)]);
    assert!(!opts().tolerates(s));
    let mask = out.mask.unwrap();
    assert_eq!(mask.data[21 * 20 + 3], MASK_OVERFLOW);
    let overlay = out.overlay.unwrap();
    assert_eq!(overlay.pixel(3, 21), [0x29, 0x79, 0xFF, 0xFF]);
    assert_eq!(overlay.pixel(3, 17), [0xB0, 0xB0, 0xB0, 0xFF]);

    let narrower = image(10, 20, |_, _| WHITE);
    let s = diff_rgba(&base, &narrower, &[rect(5, 0, 15, 20)], &opts(), false).stats;
    assert_eq!((s.ignored_pixels, s.overflow_pixels), (5 * 20, 10 * 20));
    assert_eq!(s.bbox, Some(rect(10, 0, 10, 20)));
}

#[test]
fn aa_pixels_show_in_mask_and_overlay_when_something_else_changed() {
    let base = diagonal(WHITE);
    let mut head = diagonal(GRAY);
    for x in 0..2 {
        for y in 12..14 {
            set(&mut head, x, y, [255, 0, 0, 255]);
        }
    }
    let out = diff_rgba(&base, &head, &[], &opts(), true);
    assert_eq!((out.stats.diff_pixels, out.stats.aa_pixels), (4, 16));
    assert_eq!(out.stats.regions, vec![rect(0, 12, 2, 2)]);
    let mask = out.mask.unwrap();
    assert_eq!(mask.data[5 * 16 + 5], MASK_AA);
    assert_eq!(out.overlay.unwrap().pixel(5, 5), [0xFF, 0xC4, 0x00, 0xFF]);
}

fn png(img: &storydiff_image::RgbaImage, level: PngLevel) -> Vec<u8> {
    encode_png(img, level).unwrap()
}

#[test]
fn tier0_needs_neither_decode_nor_baseline() {
    let garbage = b"definitely not a png".to_vec();
    let baseline = ImageRef {
        blob: blob_id(&garbage),
        ..image_ref(&png(&diagonal(WHITE), PngLevel::Fast), &diagonal(WHITE))
    };
    let result = compare_png(&garbage, &baseline, &[], &opts(), || {
        panic!("fetched baseline")
    });
    assert_eq!(
        result.unwrap(),
        Comparison::Unchanged {
            tier: MatchTier::FileHash,
            head_ref: None,
            sub_threshold_pixels: 0
        }
    );
}

#[test]
fn tier1_matches_pixels_across_encoders_without_fetching() {
    let img = diagonal(GRAY);
    let fast = png(&img, PngLevel::Fast);
    let balanced = png(&img, PngLevel::Balanced);
    let baseline = image_ref(&fast, &img);
    let Comparison::Unchanged {
        tier: MatchTier::PixelHash,
        head_ref: Some(head),
        ..
    } = compare_png(&balanced, &baseline, &[], &opts(), || {
        panic!("fetched baseline")
    })
    .unwrap()
    else {
        panic!("expected a pixel-hash match");
    };
    assert_eq!(head, image_ref(&balanced, &img));
    assert_ne!(head.blob, baseline.blob);
}

#[test]
fn tier2_reports_changes_with_artifacts() {
    let base = image(8, 8, |_, _| WHITE);
    let mut head = base.clone();
    set(&mut head, 3, 3, BLACK);
    let (base_png, head_png) = (png(&base, PngLevel::Fast), png(&head, PngLevel::Fast));
    let fetches = Cell::new(0);
    let fetch = || {
        fetches.set(fetches.get() + 1);
        Ok(base_png.clone())
    };
    let Comparison::Changed {
        head_ref,
        stats,
        mask_png,
        overlay_png,
    } = compare_png(&head_png, &image_ref(&base_png, &base), &[], &opts(), fetch).unwrap()
    else {
        panic!("expected a change");
    };
    assert_eq!(fetches.get(), 1);
    assert_eq!(head_ref, image_ref(&head_png, &head));
    assert_eq!(stats.diff_pixels, 1);
    assert_eq!(stats.mask, Some(blob_id(&mask_png)));
    assert_eq!(stats.overlay, Some(blob_id(&overlay_png)));
    assert_eq!(
        decode_png(&mask_png).unwrap().pixel(3, 3),
        [0xFF, 0x00, 0x50, 0xFF]
    );
    assert_eq!(
        decode_png(&overlay_png).unwrap().pixel(3, 3),
        [0xFF, 0x00, 0x50, 0xFF]
    );
}

#[test]
fn tier2_tolerates_small_changes_and_counts_sub_threshold() {
    let base = image(8, 8, |_, _| WHITE);
    let mut head = base.clone();
    set(&mut head, 3, 3, BLACK);
    set(&mut head, 6, 6, [250, 250, 250, 255]);
    let (base_png, head_png) = (png(&base, PngLevel::Fast), png(&head, PngLevel::Fast));
    let lenient = DiffOptions {
        max_diff_pixels: Some(1),
        max_diff_ratio: Some(0.5),
        ..opts()
    };
    let result = compare_png(
        &head_png,
        &image_ref(&base_png, &base),
        &[],
        &lenient,
        || Ok(base_png.clone()),
    );
    let Comparison::Unchanged {
        tier: MatchTier::WithinTolerance,
        head_ref: Some(_),
        sub_threshold_pixels: 1,
    } = result.unwrap()
    else {
        panic!("expected a tolerated diff");
    };
}

#[test]
fn compare_surfaces_fetch_errors_and_bad_options() {
    let base = image(4, 4, |_, _| WHITE);
    let head = image(4, 4, |_, _| BLACK);
    let (base_png, head_png) = (png(&base, PngLevel::Fast), png(&head, PngLevel::Fast));
    let baseline = image_ref(&base_png, &base);
    let err = compare_png(&head_png, &baseline, &[], &opts(), || {
        Err(ImageError::Fetch("gone".into()))
    });
    assert!(matches!(err, Err(ImageError::Fetch(_))));
    let bad = DiffOptions {
        threshold: 2.0,
        ..opts()
    };
    assert!(matches!(
        compare_png(&head_png, &baseline, &[], &bad, || Ok(base_png.clone())),
        Err(ImageError::Options(_))
    ));
}

#[test]
fn pair_comparison_reports_both_refs() {
    let base = image(6, 6, |_, _| WHITE);
    let head = image(6, 7, |_, _| WHITE);
    let (base_png, head_png) = (png(&base, PngLevel::Fast), png(&head, PngLevel::Fast));
    let pair = compare_pair_png(&base_png, &head_png, &[], &opts()).unwrap();
    assert!(pair.changed);
    assert_eq!(pair.base, image_ref(&base_png, &base));
    assert_eq!(pair.head, image_ref(&head_png, &head));
    assert_eq!(pair.stats.overflow_pixels, 6);
    assert_eq!(pair.stats.mask, pair.mask_png.as_deref().map(blob_id));

    let same = compare_pair_png(&base_png, &base_png, &[], &opts()).unwrap();
    assert!(!same.changed && same.mask_png.is_none() && same.overlay_png.is_none());
}

#[test]
fn regions_cover_every_change_and_stay_capped() {
    let base = image(1024, 1024, |_, _| WHITE);
    let mut head = base.clone();
    let mut points = Vec::new();
    for ty in (0..32).step_by(2) {
        for tx in (0..32).step_by(2) {
            let (x, y) = (tx * 32 + 9, ty * 32 + 17);
            set(&mut head, x, y, BLACK);
            points.push((x, y));
        }
    }
    let s = diff_rgba(&base, &head, &[], &opts(), false).stats;
    assert_eq!(s.diff_pixels, 256);
    assert!(s.regions.len() <= 64, "{}", s.regions.len());
    for (x, y) in points {
        assert!(
            s.regions.iter().any(|r| contains(r, x, y)),
            "({x}, {y}) uncovered"
        );
    }
    let areas: Vec<u64> = s
        .regions
        .iter()
        .map(|r| u64::from(r.width) * u64::from(r.height))
        .collect();
    assert!(areas.windows(2).all(|w| w[0] >= w[1]), "{areas:?}");
}
