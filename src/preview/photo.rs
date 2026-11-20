//! Photos people upload as a profile picture or a project cover. Only what is made from them is
//! kept; these checks run before a single pixel is decoded.

use image::{DynamicImage, ImageDecoder, ImageReader};
use std::io::Cursor;

/// Largest photo accepted.
pub const MAX_BYTES: usize = 25 * 1024 * 1024;

/// Largest edge, and most pixels, we will decode (a guard against decompression bombs).
const MAX_DIMENSION: u32 = 16_000;
const MAX_PIXELS: u64 = 100_000_000;

/// Decodes `bytes` (JPEG, PNG, GIF, WebP or BMP), turned the way the camera's EXIF says it was held.
pub fn decode_upright(bytes: &[u8]) -> Result<DynamicImage, String> {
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
        || u64::from(w) * u64::from(h) > MAX_PIXELS
    {
        return Err("that picture is too large".into());
    }
    let orientation = decoder.orientation().map_err(|e| e.to_string())?;
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    img.apply_orientation(orientation);
    Ok(img)
}
