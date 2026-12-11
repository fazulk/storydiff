#![allow(dead_code)]

use storydiff_core::Rect;
use storydiff_image::RgbaImage;

pub const WHITE: [u8; 4] = [255, 255, 255, 255];
pub const BLACK: [u8; 4] = [0, 0, 0, 255];
pub const GRAY: [u8; 4] = [128, 128, 128, 255];

pub fn image(width: u32, height: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> RgbaImage {
    let data = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .flat_map(|(x, y)| f(x, y))
        .collect();
    RgbaImage::new(width, height, data).unwrap()
}

pub fn set(img: &mut RgbaImage, x: u32, y: u32, rgba: [u8; 4]) {
    let i = (y * img.width + x) as usize * 4;
    img.data[i..i + 4].copy_from_slice(&rgba);
}

pub fn contains(r: &Rect, x: u32, y: u32) -> bool {
    (r.x..r.x + r.width).contains(&x) && (r.y..r.y + r.height).contains(&y)
}

pub fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}
