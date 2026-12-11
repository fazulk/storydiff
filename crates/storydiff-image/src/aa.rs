//! Vysniauskas (2009) anti-aliasing detection, as used by `pixelmatch`.

use crate::codec::RgbaImage;
use crate::yiq::y_delta;

struct Neighborhood {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    on_edge: bool,
}

fn neighborhood(x: u32, y: u32, width: u32, height: u32) -> Neighborhood {
    let (x0, y0) = (x.saturating_sub(1), y.saturating_sub(1));
    let (x1, y1) = ((x + 1).min(width - 1), (y + 1).min(height - 1));
    Neighborhood {
        x0,
        y0,
        x1,
        y1,
        on_edge: x == x0 || x == x1 || y == y0 || y == y1,
    }
}

/// Whether `(x, y)` in `img` looks like an anti-aliased edge pixel that `other` renders differently.
///
/// `width` and `height` bound the 3x3 neighborhoods and may be smaller than `img` (the overlap of
/// two differently sized images); indexing uses `img`'s own stride.
pub fn is_antialiased(
    img: &RgbaImage,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    other: &RgbaImage,
) -> bool {
    let n = neighborhood(x, y, width, height);
    let center = img.pixel(x, y);
    let mut zeroes = u32::from(n.on_edge);
    let (mut min, mut max) = (0.0, 0.0);
    let (mut darkest, mut brightest) = ((0, 0), (0, 0));
    for nx in n.x0..=n.x1 {
        for ny in n.y0..=n.y1 {
            if (nx, ny) == (x, y) {
                continue;
            }
            let neighbor = img.pixel(nx, ny);
            let delta = if neighbor == center {
                0.0
            } else {
                y_delta(center, neighbor)
            };
            if delta == 0.0 {
                zeroes += 1;
                if zeroes > 2 {
                    return false;
                }
            } else if delta < min {
                min = delta;
                darkest = (nx, ny);
            } else if delta > max {
                max = delta;
                brightest = (nx, ny);
            }
        }
    }
    if min == 0.0 || max == 0.0 {
        return false;
    }
    let flat_in_both = |(px, py)| {
        has_many_siblings(img, px, py, width, height)
            && has_many_siblings(other, px, py, width, height)
    };
    flat_in_both(darkest) || flat_in_both(brightest)
}

/// Whether `(x, y)` has at least three identical neighbors (image edges count as one).
pub fn has_many_siblings(img: &RgbaImage, x: u32, y: u32, width: u32, height: u32) -> bool {
    let n = neighborhood(x, y, width, height);
    let center = img.pixel(x, y);
    let mut zeroes = u32::from(n.on_edge);
    for nx in n.x0..=n.x1 {
        for ny in n.y0..=n.y1 {
            if (nx, ny) != (x, y) && img.pixel(nx, ny) == center {
                zeroes += 1;
                if zeroes > 2 {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: [u8; 4] = [255; 4];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    const GRAY: [u8; 4] = [128, 128, 128, 255];

    fn image(width: u32, height: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> RgbaImage {
        let data = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| f(x, y))
            .collect();
        RgbaImage::new(width, height, data).unwrap()
    }

    #[test]
    fn gray_step_on_a_hard_edge_is_antialiased() {
        let base = image(8, 8, |x, y| if x < y { BLACK } else { WHITE });
        let head = image(8, 8, |x, y| match x.cmp(&y) {
            std::cmp::Ordering::Less => BLACK,
            std::cmp::Ordering::Equal => GRAY,
            std::cmp::Ordering::Greater => WHITE,
        });
        assert!(is_antialiased(&head, 4, 4, 8, 8, &base));
    }

    #[test]
    fn a_solid_block_is_not_antialiased() {
        let head = image(8, 8, |x, y| {
            if (3..5).contains(&x) && (3..5).contains(&y) {
                BLACK
            } else {
                WHITE
            }
        });
        let base = image(8, 8, |_, _| WHITE);
        assert!(!is_antialiased(&head, 3, 3, 8, 8, &base));
        assert!(!is_antialiased(&base, 3, 3, 8, 8, &head));
    }

    #[test]
    fn siblings_count_edges_once() {
        let flat = image(3, 3, |_, _| WHITE);
        assert!(has_many_siblings(&flat, 0, 0, 3, 3));
        let lonely = image(3, 3, |x, y| if (x, y) == (1, 1) { BLACK } else { WHITE });
        assert!(!has_many_siblings(&lonely, 1, 1, 3, 3));
    }
}
