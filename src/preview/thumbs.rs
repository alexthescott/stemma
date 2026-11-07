//! Thumbnails: the `image` crate for common formats, ffmpeg for the rest.

use super::ffmpeg;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageReader};
use std::ffi::OsStr;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::time::Duration;

/// Longest side of each thumbnail kind.
pub const SIZES: [(&str, u32); 2] = [("thumb256", 256), ("thumb1024", 1024)];

/// Most pixels we decode into memory (about 400 MB as RGBA). A tiny file can declare enormous
/// dimensions, and four preview workers decode at once.
const MAX_PIXELS: u64 = 100_000_000;

/// Formats the `image` crate (with our enabled features) can decode.
pub fn decodable_natively(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
}

/// Writes a thumbnail with long side <= `max`, never upscaling. Returns the file extension used.
pub fn thumbnail_native(src: &Path, dest_stem: &Path, max: u32) -> Result<&'static str, String> {
    let reader = ImageReader::open(src)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(format!("image is too large to preview ({w}x{h})"));
    }
    let orientation = decoder.orientation().map_err(|e| e.to_string())?;
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    img.apply_orientation(orientation);

    let thumb = if img.width() <= max && img.height() <= max {
        img
    } else {
        img.resize(max, max, FilterType::Triangle)
    };
    let has_alpha = thumb.color().has_alpha();
    let ext = if has_alpha { "png" } else { "jpg" };
    let dest = dest_stem.with_extension(ext);
    let mut out = BufWriter::new(File::create(&dest).map_err(|e| e.to_string())?);
    if has_alpha {
        thumb
            .write_to(&mut out, image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
    } else {
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85);
        thumb
            .to_rgb8()
            .write_with_encoder(enc)
            .map_err(|e| e.to_string())?;
    }
    Ok(ext)
}

/// ffmpeg fallback for TIFF, HEIC and anything else it can decode: first frame as JPEG.
pub fn thumbnail_ffmpeg(
    ffmpeg_bin: &Path,
    src: &Path,
    dest_stem: &Path,
    max: u32,
) -> Result<&'static str, String> {
    let dest = dest_stem.with_extension("jpg");
    // Shrink the long side to `max`, keep aspect ratio, never enlarge.
    let filter = format!("scale='if(gt(a,1),min({max},iw),-2)':'if(gt(a,1),-2,min({max},ih))'");
    ffmpeg::run(
        ffmpeg_bin,
        &[
            OsStr::new(ffmpeg::SAFE_INPUT[0]),
            OsStr::new(ffmpeg::SAFE_INPUT[1]),
            OsStr::new("-i"),
            src.as_os_str(),
            OsStr::new("-frames:v"),
            OsStr::new("1"),
            OsStr::new("-vf"),
            OsStr::new(&filter),
            OsStr::new("-q:v"),
            OsStr::new("3"),
            dest.as_os_str(),
        ],
        Duration::from_secs(120),
    )?;
    Ok("jpg")
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, Rgba, RgbaImage};

    #[test]
    fn shrinks_large_image_keeping_aspect_and_uses_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big.png");
        RgbImage::from_fn(2000, 1000, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 90])
        })
        .save(&src)
        .unwrap();
        let ext = thumbnail_native(&src, &dir.path().join("t256"), 256).unwrap();
        assert_eq!(ext, "jpg");
        let out = image::open(dir.path().join("t256.jpg")).unwrap();
        assert_eq!((out.width(), out.height()), (256, 128));
    }

    #[test]
    fn small_images_are_not_upscaled() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("small.png");
        RgbImage::new(100, 50).save(&src).unwrap();
        thumbnail_native(&src, &dir.path().join("t"), 1024).unwrap();
        let out = image::open(dir.path().join("t.jpg")).unwrap();
        assert_eq!((out.width(), out.height()), (100, 50));
    }

    #[test]
    fn transparency_keeps_png() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.png");
        RgbaImage::from_pixel(600, 600, Rgba([10, 20, 30, 128]))
            .save(&src)
            .unwrap();
        assert_eq!(
            thumbnail_native(&src, &dir.path().join("t"), 256).unwrap(),
            "png"
        );
        assert!(dir.path().join("t.png").is_file());
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("bad.png");
        std::fs::write(&src, b"definitely not a png").unwrap();
        assert!(thumbnail_native(&src, &dir.path().join("t"), 256).is_err());
    }

    #[test]
    fn ffmpeg_fallback_handles_tiff() {
        let tools = ffmpeg::MediaTools::detect();
        let Some(bin) = tools.ffmpeg else { return };
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("pic.tif");
        ffmpeg::run(
            &bin,
            &[
                OsStr::new("-f"),
                OsStr::new("lavfi"),
                OsStr::new("-i"),
                OsStr::new("color=c=red:s=1600x800:d=1"),
                OsStr::new("-frames:v"),
                OsStr::new("1"),
                src.as_os_str(),
            ],
            Duration::from_secs(30),
        )
        .unwrap();
        assert!(!decodable_natively("tif"));
        thumbnail_ffmpeg(&bin, &src, &dir.path().join("t"), 256).unwrap();
        let out = image::open(dir.path().join("t.jpg")).unwrap();
        assert_eq!((out.width(), out.height()), (256, 128));
    }
}
