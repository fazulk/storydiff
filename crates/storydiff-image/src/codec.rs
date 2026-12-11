use std::io::Cursor;

use png::{BitDepth, ColorType, Compression, Transformations};
use storydiff_core::ConfigError;
use thiserror::Error;

/// Largest decoded image or diff canvas accepted, checked before any pixel buffer is allocated.
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

pub const MASK_SAME: u8 = 0;
pub const MASK_CHANGED: u8 = 1;
pub const MASK_AA: u8 = 2;
pub const MASK_OVERFLOW: u8 = 3;

pub(crate) const MASK_PALETTE: [[u8; 3]; 4] = [
    [0x00, 0x00, 0x00],
    [0xFF, 0x00, 0x50],
    [0xFF, 0xC4, 0x00],
    [0x29, 0x79, 0xFF],
];

#[derive(Debug, Error)]
pub enum ImageError {
    #[error("png decode failed: {0}")]
    Decode(#[from] png::DecodingError),
    #[error("png encode failed: {0}")]
    Encode(#[from] png::EncodingError),
    #[error("image {width}x{height} exceeds the {MAX_PIXELS} pixel limit")]
    TooLarge { width: u32, height: u32 },
    #[error("image dimensions {width}x{height} must be nonzero")]
    ZeroSize { width: u32, height: u32 },
    #[error("{width}x{height} image needs {expected} bytes, got {actual}")]
    BadLength {
        width: u32,
        height: u32,
        expected: usize,
        actual: usize,
    },
    #[error("png decoded to unsupported {0:?} at {1:?}")]
    Unsupported(ColorType, BitDepth),
    #[error(transparent)]
    Options(#[from] ConfigError),
    #[error("baseline fetch failed")]
    Fetch(#[source] Box<dyn std::error::Error + Send + Sync>),
}

pub(crate) fn pixel_at(rgba: &[u8], i: usize) -> [u8; 4] {
    let p = &rgba[i * 4..i * 4 + 4];
    [p[0], p[1], p[2], p[3]]
}

/// The pixel count of a `width x height` image, or `ZeroSize`/`TooLarge` past `MAX_PIXELS`.
pub fn checked_pixels(width: u32, height: u32) -> Result<usize, ImageError> {
    if width == 0 || height == 0 {
        return Err(ImageError::ZeroSize { width, height });
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_PIXELS {
        return Err(ImageError::TooLarge { width, height });
    }
    usize::try_from(pixels).map_err(|_| ImageError::TooLarge { width, height })
}

fn widen_gray_alpha_in_place(buf: &mut [u8], pixels: usize) {
    for i in (0..pixels).rev() {
        let (gray, alpha) = (buf[i * 2], buf[i * 2 + 1]);
        buf[i * 4..i * 4 + 4].copy_from_slice(&[gray, gray, gray, alpha]);
    }
}

fn check_len(
    width: u32,
    height: u32,
    bytes_per_pixel: usize,
    actual: usize,
) -> Result<(), ImageError> {
    let expected = checked_pixels(width, height)? * bytes_per_pixel;
    if actual == expected {
        Ok(())
    } else {
        Err(ImageError::BadLength {
            width,
            height,
            expected,
            actual,
        })
    }
}

/// Straight (non-premultiplied) 8-bit RGBA, row-major, `data.len() == width * height * 4`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbaImage {
    pub fn new(width: u32, height: u32, data: Vec<u8>) -> Result<Self, ImageError> {
        check_len(width, height, 4, data.len())?;
        Ok(Self {
            width,
            height,
            data,
        })
    }

    pub fn filled(width: u32, height: u32, rgba: [u8; 4]) -> Result<Self, ImageError> {
        let pixels = checked_pixels(width, height)?;
        Ok(Self {
            width,
            height,
            data: rgba.repeat(pixels),
        })
    }

    pub(crate) fn validate(&self) -> Result<(), ImageError> {
        check_len(self.width, self.height, 4, self.data.len())
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        pixel_at(&self.data, y as usize * self.width as usize + x as usize)
    }

    pub(crate) fn row(&self, y: u32) -> &[u8] {
        let stride = self.width as usize * 4;
        let start = y as usize * stride;
        &self.data[start..start + stride]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PngLevel {
    #[default]
    Fast,
    Balanced,
}

impl From<PngLevel> for Compression {
    fn from(level: PngLevel) -> Self {
        match level {
            PngLevel::Fast => Compression::Fast,
            PngLevel::Balanced => Compression::Balanced,
        }
    }
}

/// One `MASK_*` class byte per pixel, row-major over the diff canvas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffMask {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

pub fn decode_png(bytes: &[u8]) -> Result<RgbaImage, ImageError> {
    decode_png_reuse(bytes, Vec::new())
}

/// Decodes any PNG color type and bit depth to RGBA8, reusing `buf`'s allocation.
pub fn decode_png_reuse(bytes: &[u8], mut buf: Vec<u8>) -> Result<RgbaImage, ImageError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(
        Transformations::EXPAND | Transformations::STRIP_16 | Transformations::ALPHA,
    );
    let info = decoder.read_header_info()?;
    let (width, height) = (info.width, info.height);
    let pixels = checked_pixels(width, height)?;
    let mut reader = decoder.read_info()?;
    // EXPAND | ALPHA turns gray into gray+alpha and everything else into RGBA.
    let channels = match reader.output_color_type() {
        (ColorType::Rgba, BitDepth::Eight) => 4,
        (ColorType::GrayscaleAlpha, BitDepth::Eight) => 2,
        (color, depth) => return Err(ImageError::Unsupported(color, depth)),
    };
    buf.clear();
    buf.resize(pixels * 4, 0);
    reader.next_frame(&mut buf[..pixels * channels])?;
    if channels == 2 {
        widen_gray_alpha_in_place(&mut buf, pixels);
    }
    Ok(RgbaImage {
        width,
        height,
        data: buf,
    })
}

pub fn encode_png(image: &RgbaImage, level: PngLevel) -> Result<Vec<u8>, ImageError> {
    image.validate()?;
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
    encoder.set_color(ColorType::Rgba);
    encoder.set_depth(BitDepth::Eight);
    encoder.set_compression(level.into());
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&image.data)?;
    writer.finish()?;
    Ok(out)
}

/// Encodes a mask as a 2-bit indexed PNG: transparent, `#FF0050`, `#FFC400`, `#2979FF`.
pub fn encode_indexed_mask(mask: &DiffMask) -> Result<Vec<u8>, ImageError> {
    check_len(mask.width, mask.height, 1, mask.data.len())?;
    let width = mask.width as usize;
    let stride = width.div_ceil(4);
    let mut packed = vec![0u8; stride * mask.height as usize];
    for (dst, src) in packed
        .chunks_exact_mut(stride)
        .zip(mask.data.chunks_exact(width))
    {
        for (x, &class) in src.iter().enumerate() {
            dst[x / 4] |= (class & 0b11) << (6 - 2 * (x % 4));
        }
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, mask.width, mask.height);
    encoder.set_color(ColorType::Indexed);
    encoder.set_depth(BitDepth::Two);
    encoder.set_palette(MASK_PALETTE.as_flattened());
    encoder.set_trns(&[0u8][..]);
    encoder.set_compression(Compression::Fast);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&packed)?;
    writer.finish()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_raw(
        width: u32,
        height: u32,
        color: ColorType,
        depth: BitDepth,
        data: &[u8],
    ) -> Vec<u8> {
        encode_with(width, height, color, depth, data, |_| {})
    }

    fn encode_with(
        width: u32,
        height: u32,
        color: ColorType,
        depth: BitDepth,
        data: &[u8],
        configure: impl FnOnce(&mut png::Encoder<'_, &mut Vec<u8>>),
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(color);
        encoder.set_depth(depth);
        configure(&mut encoder);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        out
    }

    #[test]
    fn decodes_rgba8_unchanged() {
        let data = [1, 2, 3, 4, 250, 251, 252, 253];
        let png = encode_raw(2, 1, ColorType::Rgba, BitDepth::Eight, &data);
        let img = decode_png(&png).unwrap();
        assert_eq!((img.width, img.height), (2, 1));
        assert_eq!(img.data, data);
    }

    #[test]
    fn decodes_rgb8_as_opaque_rgba() {
        let png = encode_raw(
            2,
            1,
            ColorType::Rgb,
            BitDepth::Eight,
            &[10, 20, 30, 40, 50, 60],
        );
        assert_eq!(
            decode_png(&png).unwrap().data,
            [10, 20, 30, 255, 40, 50, 60, 255]
        );
    }

    #[test]
    fn decodes_grayscale_and_gray_alpha() {
        let gray = encode_raw(3, 1, ColorType::Grayscale, BitDepth::Eight, &[0, 128, 255]);
        assert_eq!(
            decode_png(&gray).unwrap().data,
            [0, 0, 0, 255, 128, 128, 128, 255, 255, 255, 255, 255]
        );
        let ga = encode_raw(
            2,
            1,
            ColorType::GrayscaleAlpha,
            BitDepth::Eight,
            &[7, 8, 9, 10],
        );
        assert_eq!(decode_png(&ga).unwrap().data, [7, 7, 7, 8, 9, 9, 9, 10]);
        let gray1 = encode_raw(8, 1, ColorType::Grayscale, BitDepth::One, &[0b1000_0001]);
        let img = decode_png(&gray1).unwrap();
        assert_eq!(img.pixel(0, 0), [255, 255, 255, 255]);
        assert_eq!(img.pixel(1, 0), [0, 0, 0, 255]);
        assert_eq!(img.pixel(7, 0), [255, 255, 255, 255]);
    }

    #[test]
    fn decodes_indexed_with_and_without_trns() {
        const PALETTE: [u8; 6] = [255, 0, 0, 0, 0, 255];
        let plain = encode_with(2, 1, ColorType::Indexed, BitDepth::Eight, &[0, 1], |e| {
            e.set_palette(&PALETTE[..]);
        });
        assert_eq!(
            decode_png(&plain).unwrap().data,
            [255, 0, 0, 255, 0, 0, 255, 255]
        );
        let with_trns = encode_with(2, 1, ColorType::Indexed, BitDepth::Eight, &[0, 1], |e| {
            e.set_palette(&PALETTE[..]);
            e.set_trns(&[64u8][..]);
        });
        assert_eq!(
            decode_png(&with_trns).unwrap().data,
            [255, 0, 0, 64, 0, 0, 255, 255]
        );
    }

    #[test]
    fn decodes_16_bit_by_keeping_high_bytes() {
        let data = [0x12, 0x34, 0xAB, 0xCD, 0xFF, 0x00, 0x80, 0x01];
        let png = encode_raw(1, 1, ColorType::Rgba, BitDepth::Sixteen, &data);
        assert_eq!(decode_png(&png).unwrap().data, [0x12, 0xAB, 0xFF, 0x80]);
    }

    #[test]
    fn reuse_keeps_the_callers_allocation() {
        let png = encode_raw(2, 2, ColorType::Rgb, BitDepth::Eight, &[9; 12]);
        let buf = Vec::with_capacity(1024);
        let img = decode_png_reuse(&png, buf).unwrap();
        assert!(img.data.capacity() >= 1024);
        assert_eq!(img.data, [9, 9, 9, 255].repeat(4));
    }

    fn header_only(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(ColorType::Rgba);
        drop(encoder.write_header().unwrap());
        out
    }

    #[test]
    fn rejects_images_over_64_megapixels_before_allocating() {
        assert!(matches!(
            decode_png(&header_only(8193, 8192)),
            Err(ImageError::TooLarge {
                width: 8193,
                height: 8192
            })
        ));
    }

    #[test]
    fn exactly_max_pixels_passes_the_size_guard() {
        assert!(matches!(
            decode_png(&header_only(8192, 8192)),
            Err(ImageError::Decode(_))
        ));
    }

    #[test]
    fn rejects_garbage_and_bad_lengths() {
        assert!(matches!(
            decode_png(b"not a png"),
            Err(ImageError::Decode(_))
        ));
        assert!(matches!(
            RgbaImage::new(2, 2, vec![0; 15]),
            Err(ImageError::BadLength {
                expected: 16,
                actual: 15,
                ..
            })
        ));
        assert!(matches!(
            RgbaImage::new(0, 2, vec![]),
            Err(ImageError::ZeroSize { .. })
        ));
        let bad = RgbaImage {
            width: 3,
            height: 3,
            data: vec![0; 4],
        };
        assert!(matches!(
            encode_png(&bad, PngLevel::Fast),
            Err(ImageError::BadLength { .. })
        ));
    }

    #[test]
    fn encode_round_trips_at_both_levels() {
        let img = RgbaImage::new(3, 2, (0..24).collect()).unwrap();
        for level in [PngLevel::Fast, PngLevel::Balanced] {
            assert_eq!(decode_png(&encode_png(&img, level).unwrap()).unwrap(), img);
        }
    }

    #[test]
    fn indexed_mask_round_trips_through_palette() {
        let classes = [
            MASK_SAME,
            MASK_CHANGED,
            MASK_AA,
            MASK_OVERFLOW,
            MASK_CHANGED,
        ];
        let mask = DiffMask {
            width: 5,
            height: 2,
            data: classes
                .iter()
                .chain(classes.iter().rev())
                .copied()
                .collect(),
        };
        let png = encode_indexed_mask(&mask).unwrap();
        let info = png::Decoder::new(Cursor::new(&png[..]))
            .read_info()
            .unwrap()
            .info()
            .clone();
        assert_eq!(
            (info.color_type, info.bit_depth),
            (ColorType::Indexed, BitDepth::Two)
        );
        let colors = [
            [0, 0, 0, 0],
            [0xFF, 0x00, 0x50, 0xFF],
            [0xFF, 0xC4, 0x00, 0xFF],
            [0x29, 0x79, 0xFF, 0xFF],
        ];
        let img = decode_png(&png).unwrap();
        for (i, &class) in mask.data.iter().enumerate() {
            let (x, y) = (i as u32 % 5, i as u32 / 5);
            assert_eq!(img.pixel(x, y), colors[class as usize], "pixel {x},{y}");
        }
    }
}
