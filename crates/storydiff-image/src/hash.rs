use storydiff_core::{BlobId, Digest, ImageRef, PixelHash};

use crate::codec::RgbaImage;

pub fn blob_id(png_bytes: &[u8]) -> BlobId {
    BlobId(Digest::from_bytes(blake3::hash(png_bytes).into()))
}

/// Encoder-independent identity: `blake3("sdpx1" || width_le || height_le || rgba8)`.
pub fn pixel_hash(img: &RgbaImage) -> PixelHash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"sdpx1");
    hasher.update(&img.width.to_le_bytes());
    hasher.update(&img.height.to_le_bytes());
    hasher.update(&img.data);
    PixelHash(Digest::from_bytes(hasher.finalize().into()))
}

pub fn image_ref(png_bytes: &[u8], img: &RgbaImage) -> ImageRef {
    image_ref_with_blob(blob_id(png_bytes), png_bytes.len(), img)
}

pub(crate) fn image_ref_with_blob(blob: BlobId, png_len: usize, img: &RgbaImage) -> ImageRef {
    ImageRef {
        blob,
        pixels: pixel_hash(img),
        width: img.width,
        height: img.height,
        bytes: png_len as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{PngLevel, decode_png, encode_png};

    #[test]
    fn pixel_hash_ignores_the_encoder() {
        let img = RgbaImage::new(4, 3, (0..48).map(|i| (i * 37 % 251) as u8).collect()).unwrap();
        let fast = encode_png(&img, PngLevel::Fast).unwrap();
        let balanced = encode_png(&img, PngLevel::Balanced).unwrap();
        assert_ne!(blob_id(&fast), blob_id(&balanced));
        let (a, b) = (decode_png(&fast).unwrap(), decode_png(&balanced).unwrap());
        assert_eq!(pixel_hash(&a), pixel_hash(&b));
        assert_eq!(pixel_hash(&a), pixel_hash(&img));
    }

    #[test]
    fn pixel_hash_includes_dimensions() {
        let wide = RgbaImage::filled(4, 1, [1, 2, 3, 4]).unwrap();
        let tall = RgbaImage::filled(1, 4, [1, 2, 3, 4]).unwrap();
        assert_eq!(wide.data, tall.data);
        assert_ne!(pixel_hash(&wide), pixel_hash(&tall));
    }

    #[test]
    fn image_ref_records_both_identities() {
        let img = RgbaImage::filled(2, 3, [9, 9, 9, 255]).unwrap();
        let png = encode_png(&img, PngLevel::Fast).unwrap();
        let r = image_ref(&png, &img);
        assert_eq!(r.blob, blob_id(&png));
        assert_eq!(r.pixels, pixel_hash(&img));
        assert_eq!((r.width, r.height, r.bytes), (2, 3, png.len() as u64));
    }
}
