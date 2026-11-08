//! Profile pictures: any photo in, a small square PNG out. The original is never kept.

use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageReader};
use std::io::Cursor;

/// Side of the stored avatar in pixels. Shown at most ~64 px on screen, so 256 keeps it crisp
/// on high-density displays and small (a few tens of KB).
pub const SIDE: u32 = 256;

const MAX_DIMENSION: u32 = 16_000;

/// Decodes `bytes` (honouring EXIF rotation), centre-crops to a square, scales to [`SIDE`] and
/// encodes PNG.
pub fn avatar_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut decoder = reader.into_decoder().map_err(|_| {
        "that file is not a picture I can read (try JPEG, PNG, WebP or GIF)".to_owned()
    })?;
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || w > MAX_DIMENSION
        || h > MAX_DIMENSION
        || u64::from(w) * u64::from(h) > 100_000_000
    {
        return Err("that picture is too large".into());
    }
    let orientation = decoder.orientation().map_err(|e| e.to_string())?;
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    img.apply_orientation(orientation);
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
