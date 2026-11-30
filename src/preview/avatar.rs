//! Profile pictures: any photo in, a small square PNG out. The original is never kept.

use crate::failure::Failure;
use image::imageops::FilterType;
use image::DynamicImage;
use std::io::Cursor;

/// Pixels. Shown at most ~64 px, so 256 stays crisp on high-density displays.
pub const SIDE: u32 = 256;

/// Centre-cropped to a square.
pub fn avatar_png(bytes: &[u8]) -> Result<Vec<u8>, Failure> {
    let img = super::photo::decode_upright(bytes)?;
    let (w, h) = (img.width(), img.height());
    let side = w.min(h);
    let square = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let small = image::imageops::resize(&square.to_rgba8(), SIDE, SIDE, FilterType::Lanczos3);
    let mut out = Vec::new();
    DynamicImage::ImageRgba8(small)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)?;
    Ok(out)
}
