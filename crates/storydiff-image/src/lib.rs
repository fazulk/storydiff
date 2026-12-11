//! Pure-CPU PNG codec, content hashing, and perceptual pixel diff for storydiff.
//!
//! No I/O, so the crate builds for `wasm32` unchanged.

#![forbid(unsafe_code)]

mod aa;
mod codec;
mod diff;
mod hash;
mod regions;
mod yiq;

pub use aa::{has_many_siblings, is_antialiased};
pub use codec::{
    DiffMask, ImageError, MASK_AA, MASK_CHANGED, MASK_OVERFLOW, MASK_SAME, MAX_PIXELS, PngLevel,
    RgbaImage, checked_pixels, decode_png, decode_png_reuse, encode_indexed_mask, encode_png,
};
pub use diff::{
    Comparison, DiffOutput, PairComparison, check_canvas, compare_pair_png, compare_png, diff_rgba,
};
pub use hash::{blob_id, image_ref, pixel_hash};
pub use regions::{MAX_REGIONS, TILE_SIZE};
pub use yiq::{MAX_YIQ_DELTA, color_delta, delta_limit, y_delta};
