use std::ops::Range;

use storydiff_core::{DiffOptions, DiffStats, DimensionChange, ImageRef, MatchTier, Rect};

use crate::aa::is_antialiased;
use crate::codec::{
    DiffMask, ImageError, MASK_AA, MASK_CHANGED, MASK_OVERFLOW, MASK_PALETTE, PngLevel, RgbaImage,
    checked_pixels, decode_png, encode_indexed_mask, encode_png, pixel_at,
};
use crate::hash::{blob_id, image_ref, image_ref_with_blob};
use crate::regions::TileGrid;
use crate::yiq::{color_delta, delta_limit, on_threshold_scale, y_of};

const fn opaque([r, g, b]: [u8; 3]) -> [u8; 4] {
    [r, g, b, 0xFF]
}

const OVERLAY_CHANGED: [u8; 4] = opaque(MASK_PALETTE[MASK_CHANGED as usize]);
const OVERLAY_AA: [u8; 4] = opaque(MASK_PALETTE[MASK_AA as usize]);
const OVERLAY_OVERFLOW: [u8; 4] = opaque(MASK_PALETTE[MASK_OVERFLOW as usize]);
const OVERLAY_IGNORED: [u8; 4] = [0xB0, 0xB0, 0xB0, 0xFF];
const FADED_BASE_OPACITY: f64 = 0.1;

#[derive(Debug, Clone, PartialEq)]
pub struct DiffOutput {
    pub stats: DiffStats,
    pub mask: Option<DiffMask>,
    pub overlay: Option<RgbaImage>,
}

struct IgnoreRows {
    row_starts: Vec<usize>,
    spans: Vec<(u32, u32)>,
    pixels: u64,
}

impl IgnoreRows {
    fn compile(rects: &[Rect], width: u32, height: u32) -> Self {
        let clipped: Vec<[u32; 4]> = rects
            .iter()
            .map(|r| {
                let x0 = r.x.min(width);
                let y0 = r.y.min(height);
                [
                    x0,
                    r.x.saturating_add(r.width).min(width),
                    y0,
                    r.y.saturating_add(r.height).min(height),
                ]
            })
            .filter(|[x0, x1, y0, y1]| x0 < x1 && y0 < y1)
            .collect();
        let mut rows = Self {
            row_starts: Vec::new(),
            spans: Vec::new(),
            pixels: 0,
        };
        if clipped.is_empty() {
            return rows;
        }
        rows.row_starts.reserve(height as usize + 1);
        rows.row_starts.push(0);
        let mut row_spans = Vec::new();
        for y in 0..height {
            row_spans.clear();
            row_spans.extend(
                clipped
                    .iter()
                    .filter(|[_, _, y0, y1]| (*y0..*y1).contains(&y))
                    .map(|[x0, x1, _, _]| (*x0, *x1)),
            );
            row_spans.sort_unstable();
            let row_start = rows.spans.len();
            for &(s, e) in &row_spans {
                match rows.spans[row_start..].last_mut() {
                    Some(last) if last.1 >= s => last.1 = last.1.max(e),
                    _ => rows.spans.push((s, e)),
                }
            }
            rows.pixels += rows.spans[row_start..]
                .iter()
                .map(|&(s, e)| u64::from(e - s))
                .sum::<u64>();
            rows.row_starts.push(rows.spans.len());
        }
        rows
    }

    fn row(&self, y: u32) -> &[(u32, u32)] {
        match self.row_starts.get(y as usize..y as usize + 2) {
            Some(&[start, end]) => &self.spans[start..end],
            _ => &[],
        }
    }
}

fn uncovered(spans: &[(u32, u32)], lo: u32, hi: u32) -> impl Iterator<Item = Range<u32>> + '_ {
    let mut cursor = lo;
    spans
        .iter()
        .map(Some)
        .chain([None])
        .filter_map(move |span| {
            let (s, e) = span.map_or((hi, hi), |&(s, e)| (s.clamp(lo, hi), e.clamp(lo, hi)));
            let segment = cursor..s.max(cursor);
            cursor = cursor.max(e);
            (!segment.is_empty()).then_some(segment)
        })
}

struct Tally {
    mask: DiffMask,
    tiles: TileGrid,
    diff_pixels: u64,
    aa_pixels: u64,
    sub_threshold_pixels: u64,
    overflow_pixels: u64,
    max_raw_delta: f64,
}

impl Tally {
    fn classify(&mut self, y: u32, xs: Range<u32>, class: u8) {
        let row = y as usize * self.mask.width as usize;
        self.mask.data[row + xs.start as usize..row + xs.end as usize].fill(class);
        if class != MASK_AA {
            self.tiles.mark_span(y, xs);
        }
    }
}

/// The shared top-left `max(w) x max(h)` canvas, or `TooLarge` past `MAX_PIXELS`.
pub fn check_canvas(base: &RgbaImage, head: &RgbaImage) -> Result<(u32, u32), ImageError> {
    let (width, height) = (base.width.max(head.width), base.height.max(head.height));
    checked_pixels(width, height)?;
    Ok((width, height))
}

struct Scan {
    stats: DiffStats,
    mask: DiffMask,
    ignore: IgnoreRows,
}

fn scan(base: &RgbaImage, head: &RgbaImage, ignore_rects: &[Rect], opts: &DiffOptions) -> Scan {
    for img in [base, head] {
        img.validate().expect("malformed RgbaImage");
    }
    let (width, height) = check_canvas(base, head).expect("diff canvas exceeds MAX_PIXELS");
    let (overlap_w, overlap_h) = (base.width.min(head.width), base.height.min(head.height));
    let total_pixels = u64::from(width) * u64::from(height);
    let ignore = IgnoreRows::compile(ignore_rects, overlap_w, overlap_h);
    let limit = delta_limit(opts.threshold);
    let mut tally = Tally {
        mask: DiffMask {
            width,
            height,
            data: vec![0; total_pixels as usize],
        },
        tiles: TileGrid::new(width, height),
        diff_pixels: 0,
        aa_pixels: 0,
        sub_threshold_pixels: 0,
        overflow_pixels: 0,
        max_raw_delta: 0.0,
    };

    for y in 0..height {
        let spans = ignore.row(y);
        let overflow_from = if y < overlap_h {
            let overlap_bytes = overlap_w as usize * 4;
            let base_row = &base.row(y)[..overlap_bytes];
            let head_row = &head.row(y)[..overlap_bytes];
            if base_row != head_row {
                for x in uncovered(spans, 0, overlap_w).flatten() {
                    let (b, h) = (
                        pixel_at(base_row, x as usize),
                        pixel_at(head_row, x as usize),
                    );
                    if b == h {
                        continue;
                    }
                    let delta = color_delta(b, h);
                    tally.max_raw_delta = tally.max_raw_delta.max(delta);
                    if delta <= limit {
                        tally.sub_threshold_pixels += 1;
                    } else if !opts.include_aa
                        && (is_antialiased(base, x, y, overlap_w, overlap_h, head)
                            || is_antialiased(head, x, y, overlap_w, overlap_h, base))
                    {
                        tally.aa_pixels += 1;
                        tally.classify(y, x..x + 1, MASK_AA);
                    } else {
                        tally.diff_pixels += 1;
                        tally.classify(y, x..x + 1, MASK_CHANGED);
                    }
                }
            }
            overlap_w
        } else {
            0
        };
        if overflow_from < width {
            tally.overflow_pixels += u64::from(width - overflow_from);
            tally.classify(y, overflow_from..width, MASK_OVERFLOW);
        }
    }

    let size_changed = (base.width, base.height) != (head.width, head.height);
    let changed = tally.diff_pixels + tally.overflow_pixels;
    let stats = DiffStats {
        diff_pixels: tally.diff_pixels,
        aa_pixels: tally.aa_pixels,
        sub_threshold_pixels: tally.sub_threshold_pixels,
        ignored_pixels: ignore.pixels,
        overflow_pixels: tally.overflow_pixels,
        total_pixels,
        diff_ratio: changed as f64 / total_pixels as f64,
        max_delta: on_threshold_scale(tally.max_raw_delta),
        bbox: tally.tiles.bbox(),
        regions: tally.tiles.regions(),
        size_changed,
        dimension_change: size_changed.then_some(DimensionChange {
            base_width: base.width,
            base_height: base.height,
            head_width: head.width,
            head_height: head.height,
        }),
        overlay: None,
        mask: None,
    };
    Scan {
        stats,
        mask: tally.mask,
        ignore,
    }
}

/// Compares two images aligned top-left on a `max(w) x max(h)` canvas.
///
/// Pixel classes are disjoint: `diff_pixels`, `aa_pixels`, and `sub_threshold_pixels` cover the
/// overlap, `overflow_pixels` covers canvas outside either image, and `ignored_pixels` covers
/// every overlap pixel inside an ignore rect. Ignore rects never hide overflow, so a resize always
/// shows. `diff_ratio` is `(diff + overflow) / total` and
/// `max_delta` is the largest YIQ delta on the threshold scale, `sqrt(delta / MAX_YIQ_DELTA)`.
/// A mask and overlay are rendered only when `render_artifacts` and `diff_pixels > 0` or the
/// size changed.
///
/// # Panics
///
/// If either image would fail [`RgbaImage::new`], or the canvas exceeds
/// `MAX_PIXELS` (see [`check_canvas`]).
pub fn diff_rgba(
    base: &RgbaImage,
    head: &RgbaImage,
    ignore_rects: &[Rect],
    opts: &DiffOptions,
    render_artifacts: bool,
) -> DiffOutput {
    let Scan {
        stats,
        mask,
        ignore,
    } = scan(base, head, ignore_rects, opts);
    let mask = (render_artifacts && (stats.diff_pixels > 0 || stats.size_changed)).then_some(mask);
    let overlay = mask.as_ref().map(|m| render_overlay(base, m, &ignore));
    DiffOutput {
        stats,
        mask,
        overlay,
    }
}

fn render_overlay(base: &RgbaImage, mask: &DiffMask, ignore: &IgnoreRows) -> RgbaImage {
    let width = mask.width as usize;
    let mut data = vec![0; mask.data.len() * 4];
    let rows = mask
        .data
        .chunks_exact(width)
        .zip(data.chunks_exact_mut(width * 4));
    for (y, (classes, out)) in (0..).zip(rows) {
        let base_row: &[u8] = if y < base.height { base.row(y) } else { &[] };
        for (x, (&class, px)) in classes.iter().zip(out.chunks_exact_mut(4)).enumerate() {
            px.copy_from_slice(&match class {
                MASK_CHANGED => OVERLAY_CHANGED,
                MASK_AA => OVERLAY_AA,
                MASK_OVERFLOW => OVERLAY_OVERFLOW,
                _ => base_row.get(x * 4..x * 4 + 4).map_or([255; 4], faded),
            });
        }
        for &(s, e) in ignore.row(y) {
            for px in out[s as usize * 4..e as usize * 4].chunks_exact_mut(4) {
                px.copy_from_slice(&OVERLAY_IGNORED);
            }
        }
    }
    RgbaImage {
        width: mask.width,
        height: mask.height,
        data,
    }
}

fn faded(px: &[u8]) -> [u8; 4] {
    let luma = y_of([0, 1, 2].map(|c| f64::from(px[c])));
    let v = (255.0 + (luma - 255.0) * FADED_BASE_OPACITY * f64::from(px[3]) / 255.0) as u8;
    [v, v, v, 255]
}

/// Result of the tiered comparison of a captured PNG against its baseline.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "returned once per snapshot and moved straight into Verdict::Changed(DiffStats)"
)]
pub enum Comparison {
    /// `head_ref` is `None` for `FileHash`, where the head is byte-identical to the baseline.
    Unchanged {
        tier: MatchTier,
        head_ref: Option<ImageRef>,
        sub_threshold_pixels: u64,
    },
    /// `stats.mask` and `stats.overlay` hold the blob ids of `mask_png` and `overlay_png`.
    Changed {
        head_ref: ImageRef,
        stats: DiffStats,
        mask_png: Vec<u8>,
        overlay_png: Vec<u8>,
    },
}

fn encode_artifacts(
    stats: &mut DiffStats,
    mask: &DiffMask,
    overlay: &RgbaImage,
) -> Result<(Vec<u8>, Vec<u8>), ImageError> {
    let mask_png = encode_indexed_mask(mask)?;
    let overlay_png = encode_png(overlay, PngLevel::Fast)?;
    stats.mask = Some(blob_id(&mask_png));
    stats.overlay = Some(blob_id(&overlay_png));
    Ok((mask_png, overlay_png))
}

/// Cheapest-first comparison: file hash, then pixel hash, then a full diff.
///
/// `fetch_baseline` runs only when both hashes differ.
pub fn compare_png<F>(
    head_png: &[u8],
    baseline: &ImageRef,
    ignore_rects: &[Rect],
    opts: &DiffOptions,
    fetch_baseline: F,
) -> Result<Comparison, ImageError>
where
    F: FnOnce() -> Result<Vec<u8>, ImageError>,
{
    opts.validate()?;
    let head_blob = blob_id(head_png);
    if head_blob == baseline.blob {
        return Ok(Comparison::Unchanged {
            tier: MatchTier::FileHash,
            head_ref: None,
            sub_threshold_pixels: 0,
        });
    }
    let head = decode_png(head_png)?;
    let head_ref = image_ref_with_blob(head_blob, head_png.len(), &head);
    if head_ref.pixels == baseline.pixels {
        return Ok(Comparison::Unchanged {
            tier: MatchTier::PixelHash,
            head_ref: Some(head_ref),
            sub_threshold_pixels: 0,
        });
    }
    let base = decode_png(&fetch_baseline()?)?;
    check_canvas(&base, &head)?;
    let Scan {
        mut stats,
        mask,
        ignore,
    } = scan(&base, &head, ignore_rects, opts);
    if opts.tolerates(&stats) {
        return Ok(Comparison::Unchanged {
            tier: MatchTier::WithinTolerance,
            head_ref: Some(head_ref),
            sub_threshold_pixels: stats.sub_threshold_pixels,
        });
    }
    let overlay = render_overlay(&base, &mask, &ignore);
    let (mask_png, overlay_png) = encode_artifacts(&mut stats, &mask, &overlay)?;
    Ok(Comparison::Changed {
        head_ref,
        stats,
        mask_png,
        overlay_png,
    })
}

/// Standalone comparison of two PNG files.
#[derive(Debug, Clone, PartialEq)]
pub struct PairComparison {
    pub base: ImageRef,
    pub head: ImageRef,
    /// Whether the difference exceeds the tolerance in the options.
    pub changed: bool,
    pub stats: DiffStats,
    /// Present whenever `diff_pixels > 0` or the size differs, even within tolerance.
    pub mask_png: Option<Vec<u8>>,
    pub overlay_png: Option<Vec<u8>>,
}

pub fn compare_pair_png(
    base_png: &[u8],
    head_png: &[u8],
    ignore_rects: &[Rect],
    opts: &DiffOptions,
) -> Result<PairComparison, ImageError> {
    opts.validate()?;
    let base = decode_png(base_png)?;
    let head = decode_png(head_png)?;
    check_canvas(&base, &head)?;
    let DiffOutput {
        mut stats,
        mask,
        overlay,
    } = diff_rgba(&base, &head, ignore_rects, opts, true);
    let (mask_png, overlay_png) = match (mask, overlay) {
        (Some(mask), Some(overlay)) => {
            let (m, o) = encode_artifacts(&mut stats, &mask, &overlay)?;
            (Some(m), Some(o))
        }
        _ => (None, None),
    };
    Ok(PairComparison {
        base: image_ref(base_png, &base),
        head: image_ref(head_png, &head),
        changed: !opts.tolerates(&stats),
        stats,
        mask_png,
        overlay_png,
    })
}
