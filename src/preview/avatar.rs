//! Profile pictures: any photo in, a small square PNG out. The original is never kept.

use image::imageops::FilterType;
use image::DynamicImage;
use std::io::Cursor;

/// Side of the stored avatar in pixels. Shown at most ~64 px on screen, so 256 keeps it crisp
/// on high-density displays and small (a few tens of KB).
pub const SIDE: u32 = 256;

/// Decodes `bytes` upright, centre-crops to a square, scales to [`SIDE`] and
/// encodes PNG.
pub fn avatar_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let img = super::photo::decode_upright(bytes)?;
    let (w, h) = (img.width(), img.height());
    let side = w.min(h);
    let square = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let small = image::imageops::resize(&square.to_rgba8(), SIDE, SIDE, FilterType::Lanczos3);
    let mut out = Vec::new();
    DynamicImage::ImageRgba8(small)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(out)
}
