//! Photos people upload as a profile picture or a project cover. Only what is made from them is
//! kept; these checks run before a single pixel is decoded.

use crate::failure::Failure;
use image::{DynamicImage, ImageDecoder, ImageReader};
use std::io::Cursor;

pub const MAX_BYTES: usize = crate::repo::MAX_COVER_BYTES;

/// Largest edge, and most pixels, we will decode (a guard against decompression bombs).
const MAX_DIMENSION: u32 = 16_000;
const MAX_PIXELS: u64 = 100_000_000;

/// JPEG, PNG, GIF, WebP or BMP, turned upright per the EXIF orientation.
pub fn decode_upright(bytes: &[u8]) -> Result<DynamicImage, Failure> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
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
    let orientation = decoder.orientation()?;
    let mut img = DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    Ok(img)
}
