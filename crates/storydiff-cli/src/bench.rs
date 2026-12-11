use std::hint::black_box;
use std::time::Instant;

use rayon::prelude::*;
use serde_json::{Value, json};
use storydiff_core::{DiffOptions, ExitCode};
use storydiff_image::{
    PngLevel, RgbaImage, blob_id, checked_pixels, compare_pair_png, decode_png, diff_rgba,
    encode_indexed_mask, encode_png, pixel_hash,
};

use crate::args::BenchArgs;
use crate::{Failure, Outcome, print_json};

const BATCH: usize = 32;

fn page(width: u32, height: u32) -> RgbaImage {
    let mut data = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let in_card = (x % 300) > 20 && (y % 200) > 20;
            let stroke = in_card && (y % 20) < 3 && (x.wrapping_mul(7) ^ y) % 11 < 7;
            let px = if stroke {
                [17, 24, 39, 255]
            } else if in_card {
                [219, 234, 254, 255]
            } else {
                [255, 255, 255, 255]
            };
            data.extend_from_slice(&px);
        }
    }
    RgbaImage::new(width, height, data).expect("synthetic image has a valid size")
}

fn mutate(img: &RgbaImage, fraction: f64) -> RgbaImage {
    let mut out = img.clone();
    let pixels = (img.data.len() / 4) as f64;
    let changed = (pixels * fraction).round() as usize;
    for px in out.data.chunks_exact_mut(4).take(changed) {
        px.copy_from_slice(&[255 - px[0], 80, 255 - px[2], 255]);
    }
    out
}

struct Timing {
    median: f64,
    min: f64,
    max: f64,
}

/// Times `runs` calls after one warmup and returns the warmup's output alongside.
fn time<T>(runs: u32, mut f: impl FnMut() -> T) -> (Timing, T) {
    let warmup = black_box(f());
    let mut samples: Vec<f64> = (0..runs)
        .map(|_| {
            let started = Instant::now();
            black_box(f());
            started.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    samples.sort_by(f64::total_cmp);
    let mid = samples.len() / 2;
    let median = if samples.len() % 2 == 0 {
        (samples[mid - 1] + samples[mid]) / 2.0
    } else {
        samples[mid]
    };
    let timing = Timing {
        median,
        min: samples[0],
        max: samples[samples.len() - 1],
    };
    (timing, warmup)
}

pub fn run(args: &BenchArgs) -> Outcome {
    if args.runs == 0 {
        return Err(Failure::usage("--runs must be at least 1"));
    }
    checked_pixels(args.width, args.height)
        .map_err(|e| Failure::usage(format!("--width and --height: {e}")))?;
    let encode = |img: &RgbaImage| {
        encode_png(img, PngLevel::Fast).map_err(|e| Failure::infra(e.to_string()))
    };
    let base = page(args.width, args.height);
    let one_percent = mutate(&base, 0.01);
    let everything = mutate(&base, 1.0);
    let base_png = encode(&base)?;
    let head_png = encode(&one_percent)?;
    let same = base.clone();
    let opts = DiffOptions::default();
    let include_aa = DiffOptions {
        include_aa: true,
        ..opts
    };

    let runs = args.runs;
    let cases: Vec<(&str, Timing)> = vec![
        ("tier0_blake3_png", time(runs, || blob_id(&base_png)).0),
        ("png_decode", time(runs, || decode_png(&base_png)).0),
        ("pixel_hash", time(runs, || pixel_hash(&base)).0),
        (
            "diff_identical",
            time(runs, || diff_rgba(&base, &same, &[], &opts, false)).0,
        ),
        (
            "diff_1pct_stats",
            time(runs, || diff_rgba(&base, &one_percent, &[], &opts, false)).0,
        ),
        (
            "diff_1pct_artifacts_encoded",
            time(runs, || {
                let out = diff_rgba(&base, &one_percent, &[], &opts, true);
                let mask = out.mask.as_ref().map(encode_indexed_mask);
                let overlay = out.overlay.as_ref().map(|o| encode_png(o, PngLevel::Fast));
                (mask, overlay)
            })
            .0,
        ),
        (
            "diff_100pct_aa_detect",
            time(runs, || diff_rgba(&base, &everything, &[], &opts, false)).0,
        ),
        (
            "diff_100pct_include_aa",
            time(runs, || {
                diff_rgba(&base, &everything, &[], &include_aa, false)
            })
            .0,
        ),
    ];
    let pairs: Vec<(&[u8], &[u8])> = (0..BATCH)
        .map(|_| (base_png.as_slice(), head_png.as_slice()))
        .collect();
    let (batch, compared) = time(runs, || {
        pairs
            .par_iter()
            .map(|(b, h)| compare_pair_png(b, h, &[], &opts))
            .collect::<Result<Vec<_>, _>>()
    });
    compared.map_err(|e| Failure::infra(format!("batch comparison failed: {e}")))?;
    let per_second = BATCH as f64 / (batch.median / 1000.0);

    let row = |name: &str, t: &Timing| json!({ "name": name, "median_ms": t.median, "min_ms": t.min, "max_ms": t.max });
    if args.json {
        let results: Vec<Value> = cases.iter().map(|(n, t)| row(n, t)).collect();
        print_json(&json!({
            "width": args.width,
            "height": args.height,
            "runs": runs,
            "threads": rayon::current_num_threads(),
            "results": results,
            "batch": {
                "images": BATCH,
                "median_ms": batch.median,
                "min_ms": batch.min,
                "max_ms": batch.max,
                "images_per_sec": per_second,
            },
        }));
    } else {
        println!(
            "{}x{}, {runs} runs after 1 warmup (median / min / max ms)",
            args.width, args.height
        );
        for (name, t) in &cases {
            println!(
                "  {name:<30} {:>9.3} {:>9.3} {:>9.3}",
                t.median, t.min, t.max
            );
        }
        println!(
            "  {:<30} {:>9.3} {:>9.3} {:>9.3}  ({per_second:.0} images/s on {} threads)",
            format!("batch_{BATCH}_compare_1pct"),
            batch.median,
            batch.min,
            batch.max,
            rayon::current_num_threads()
        );
    }
    Ok(ExitCode::Passed)
}
