//! Project covers: any photo becomes a 1-bit ordered-dither plate, like the built-in ones.
//!
//! The output is a PNG that is black where there is ink and transparent elsewhere, so the UI can
//! use it as a CSS mask over the theme ink (or highlight) and it works in both themes. Only this
//! small mask is kept; the original photo is never stored.

use image::imageops::FilterType;
use image::{DynamicImage, GrayImage, ImageDecoder, ImageReader, LumaA};
use std::io::Cursor;

/// Plate size in dither cells; the card is 4:3. Each cell is drawn 2x2 px, like the UI tiles.
const CELLS_W: u32 = 320;
const CELLS_H: u32 = 240;
const CELL_PX: u32 = 2;

/// Largest photo we accept, and the largest edge we will decode (a guard against decompression bombs).
pub const MAX_BYTES: usize = 25 * 1024 * 1024;
const MAX_DIMENSION: u32 = 16_000;

fn bayer8(x: u32, y: u32) -> u32 {
    const B4: [[u32; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    const B2: [[u32; 2]; 2] = [[0, 2], [3, 1]];
    4 * B4[(y % 4) as usize][(x % 4) as usize] + B2[((y / 4) % 2) as usize][((x / 4) % 2) as usize]
}

/// Decodes `bytes` (JPEG, PNG, GIF, WebP or BMP) and returns the dithered plate as PNG bytes.
pub fn plate_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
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
    Ok(encode(&plate(&img)))
}

/// Centre-crops to 4:3, shrinks, stretches the tones to the full range, then dithers.
fn plate(img: &DynamicImage) -> GrayImage {
    let flat = flatten_alpha(img);
    let small = flat
        .resize_to_fill(CELLS_W, CELLS_H, FilterType::Triangle)
        .to_luma8();
    // Auto-levels (1st..99th percentile) so a dull or dark photo still has texture.
    let mut hist = [0u32; 256];
    small.pixels().for_each(|p| hist[p.0[0] as usize] += 1);
    let total = small.width() * small.height();
    let pct = |frac: f64| {
        let target = (f64::from(total) * frac) as u32;
        let mut acc = 0;
        for (v, n) in hist.iter().enumerate() {
            acc += n;
            if acc > target {
                return v as f64;
            }
        }
        255.0
    };
    let (mut lo, hi) = (pct(0.01), pct(0.99));
    let mut span = hi - lo;
    if span < 16.0 {
        // Nearly flat: keep its tone (centred) rather than blowing noise up to full contrast.
        lo -= (16.0 - span) / 2.0;
        span = 16.0;
    }
    let mut out = GrayImage::new(CELLS_W, CELLS_H);
    for (x, y, p) in small.enumerate_pixels() {
        let light = ((f64::from(p.0[0]) - lo) / span).clamp(0.0, 1.0);
        // Ink is darkness, so dark parts of the photo are the inked parts of the plate.
        let ink = (1.0 - light) * 64.0 > f64::from(bayer8(x, y)) + 0.5;
        out.put_pixel(x, y, image::Luma([u8::from(ink)]));
    }
    out
}

/// Transparent pixels become paper-white so they dither to blank, not to black.
fn flatten_alpha(img: &DynamicImage) -> DynamicImage {
    if !img.color().has_alpha() {
        return img.clone();
    }
    let mut rgba = img.to_rgba8();
    for p in rgba.pixels_mut() {
        let a = u32::from(p.0[3]);
        for c in &mut p.0[..3] {
            *c = ((u32::from(*c) * a + 255 * (255 - a)) / 255) as u8;
        }
        p.0[3] = 255;
    }
    DynamicImage::ImageRgba8(rgba)
}

fn encode(cells: &GrayImage) -> Vec<u8> {
    let (w, h) = (CELLS_W * CELL_PX, CELLS_H * CELL_PX);
    let img = image::ImageBuffer::<LumaA<u8>, Vec<u8>>::from_fn(w, h, |x, y| {
        if cells.get_pixel(x / CELL_PX, y / CELL_PX).0[0] == 1 {
            LumaA([0, 255])
        } else {
            LumaA([0, 0])
        }
    });
    let mut out = Vec::new();
    // Writing to a Vec cannot fail.
    let _ = DynamicImage::ImageLumaA8(img)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn png_of(img: RgbImage) -> Vec<u8> {
        let mut v = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut v), image::ImageFormat::Png)
            .unwrap();
        v
    }

    fn ink_fraction(plate: &[u8]) -> f64 {
        let img = image::load_from_memory(plate).unwrap().to_luma_alpha8();
        let inked = img.pixels().filter(|p| p.0[1] == 255).count();
        inked as f64 / (img.width() * img.height()) as f64
    }

    #[test]
    fn plate_has_the_fixed_size_and_is_strictly_one_bit() {
        let src = png_of(RgbImage::from_fn(900, 300, |x, _| Rgb([(x / 4) as u8; 3])));
        let out = plate_png(&src).unwrap();
        let img = image::load_from_memory(&out).unwrap().to_luma_alpha8();
        assert_eq!((img.width(), img.height()), (CELLS_W * 2, CELLS_H * 2));
        assert!(img.pixels().all(|p| p.0 == [0, 255] || p.0 == [0, 0]));
    }

    #[test]
    fn dark_photos_ink_more_than_light_ones() {
        // A left-dark, right-light ramp, and its mirror, must differ only by position, and each
        // half must track the tone (auto-levels keeps both ends in play).
        let ramp = png_of(RgbImage::from_fn(640, 480, |x, _| {
            Rgb([(x * 255 / 639) as u8; 3])
        }));
        let out = image::load_from_memory(&plate_png(&ramp).unwrap())
            .unwrap()
            .to_luma_alpha8();
        let half = |left: bool| {
            let (x0, x1) = if left {
                (0, out.width() / 4)
            } else {
                (out.width() * 3 / 4, out.width())
            };
            let mut n = 0;
            for y in 0..out.height() {
                for x in x0..x1 {
                    n += u32::from(out.get_pixel(x, y).0[1] == 255);
                }
            }
            n
        };
        assert!(half(true) > half(false) * 3);
    }

    #[test]
    fn flat_mid_gray_is_roughly_half_ink() {
        let src = png_of(RgbImage::from_pixel(400, 300, Rgb([128; 3])));
        let f = ink_fraction(&plate_png(&src).unwrap());
        assert!((0.2..0.8).contains(&f), "ink fraction {f}");
    }

    #[test]
    fn same_photo_gives_identical_bytes() {
        let src = png_of(RgbImage::from_fn(300, 300, |x, y| Rgb([(x ^ y) as u8; 3])));
        assert_eq!(plate_png(&src).unwrap(), plate_png(&src).unwrap());
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        assert!(plate_png(b"definitely not a picture").is_err());
        assert!(plate_png(&[]).is_err());
    }
}
