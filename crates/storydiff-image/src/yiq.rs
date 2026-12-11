//! Kotsarenko and Ramos (2010) YIQ perceptual color difference, as used by `pixelmatch`.

/// `pixelmatch`'s bound on `color_delta` over all opaque RGB pairs.
pub const MAX_YIQ_DELTA: f64 = 35215.0;

/// The `color_delta` a pixel must exceed to count as different at `threshold` (`0.0..=1.0`).
pub fn delta_limit(threshold: f64) -> f64 {
    MAX_YIQ_DELTA * threshold * threshold
}

pub(crate) fn on_threshold_scale(delta: f64) -> f64 {
    (delta / MAX_YIQ_DELTA).sqrt().min(1.0)
}

fn blend_over_white(c: u8, alpha: u8) -> f64 {
    255.0 + (f64::from(c) - 255.0) * (f64::from(alpha) / 255.0)
}

fn rgb_deltas(a: [u8; 4], b: [u8; 4]) -> [f64; 3] {
    if a[3] < 255 || b[3] < 255 {
        [0, 1, 2].map(|c| blend_over_white(a[c], a[3]) - blend_over_white(b[c], b[3]))
    } else {
        [0, 1, 2].map(|c| f64::from(a[c]) - f64::from(b[c]))
    }
}

pub(crate) fn y_of([dr, dg, db]: [f64; 3]) -> f64 {
    dr * 0.29889531 + dg * 0.58662247 + db * 0.11448223
}

/// Squared perceptual distance between two pixels, in `0.0..=MAX_YIQ_DELTA`.
pub fn color_delta(a: [u8; 4], b: [u8; 4]) -> f64 {
    let d @ [dr, dg, db] = rgb_deltas(a, b);
    let y = y_of(d);
    let i = dr * 0.59597799 - dg * 0.27417610 - db * 0.32180189;
    let q = dr * 0.21147017 - dg * 0.52261711 + db * 0.31114694;
    0.5053 * y * y + 0.299 * i * i + 0.1957 * q * q
}

/// Signed brightness difference `Y(a) - Y(b)`; positive when `a` is brighter.
pub fn y_delta(a: [u8; 4], b: [u8; 4]) -> f64 {
    y_of(rgb_deltas(a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: [u8; 4] = [0, 0, 0, 255];
    const WHITE: [u8; 4] = [255, 255, 255, 255];

    #[test]
    fn deltas_are_symmetric_and_bounded() {
        let corners: Vec<[u8; 4]> = (0..8u8)
            .map(|bits| [0, 1, 2].map(|c| if bits >> c & 1 == 1 { 255 } else { 0 }))
            .map(|[r, g, b]| [r, g, b, 255])
            .collect();
        let mut largest: f64 = 0.0;
        for &a in &corners {
            for &b in &corners {
                assert_eq!(color_delta(a, b), color_delta(b, a));
                largest = largest.max(color_delta(a, b));
            }
        }
        assert!(
            largest <= MAX_YIQ_DELTA && largest > MAX_YIQ_DELTA - 1.0,
            "{largest}"
        );
        assert!(color_delta(BLACK, WHITE) < largest);
    }

    #[test]
    fn default_threshold_sits_between_gray_steps_16_and_17() {
        let limit = delta_limit(0.063);
        let gray = |v: u8| [v, v, v, 255];
        assert!(color_delta(gray(100), gray(116)) <= limit);
        assert!(color_delta(gray(100), gray(117)) > limit);
    }

    #[test]
    fn transparency_blends_onto_white() {
        assert_eq!(color_delta([0, 0, 0, 0], WHITE), 0.0);
        assert_eq!(color_delta([12, 200, 7, 0], [255, 255, 255, 0]), 0.0);
        let half_black = [0, 0, 0, 128];
        let blended = (255.0 - 255.0 * (128.0 / 255.0)) as u8;
        let expected = [blended, blended, blended, 255];
        assert!(color_delta(half_black, expected) < 1.0);
    }

    #[test]
    fn y_delta_is_signed_brightness() {
        assert!(y_delta(WHITE, BLACK) > 254.0);
        assert!(y_delta(BLACK, WHITE) < -254.0);
        assert_eq!(y_delta(BLACK, BLACK), 0.0);
    }
}
