//! Audio previews: waveform peaks (decode to mono PCM, downsample) and an AAC proxy.

use super::ffmpeg;
use serde_json::json;
use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

const SAMPLE_RATE: u32 = 8000;
/// 50 ms windows while streaming; reduced to `TARGET_PEAKS` at the end.
const WINDOW: usize = (SAMPLE_RATE / 20) as usize;
pub const TARGET_PEAKS: usize = 2000;

/// Formats every browser plays natively and compactly: no proxy needed.
pub fn browser_friendly(ext: &str) -> bool {
    matches!(ext, "mp3" | "m4a" | "aac" | "ogg" | "oga" | "opus")
}

pub fn is_audio_ext(ext: &str) -> bool {
    matches!(
        ext,
        "wav"
            | "aif"
            | "aiff"
            | "flac"
            | "mp3"
            | "m4a"
            | "aac"
            | "ogg"
            | "oga"
            | "opus"
            | "caf"
            | "wma"
    )
}

/// Max of each group, so transients survive the reduction.
fn reduce(windows: &[f32], target: usize) -> Vec<f32> {
    if windows.len() <= target {
        return windows.to_vec();
    }
    (0..target)
        .map(|i| {
            let from = i * windows.len() / target;
            let to = ((i + 1) * windows.len() / target).max(from + 1);
            windows[from..to].iter().copied().fold(0.0, f32::max)
        })
        .collect()
}

/// Decodes `src` with ffmpeg and returns the waveform JSON text.
/// Peaks are scaled so the loudest is 1.0, which keeps quiet material readable.
pub fn waveform_json(ffmpeg_bin: &Path, src: &Path) -> Result<String, String> {
    let mut child = Command::new(ffmpeg_bin)
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(src)
        .args([
            "-vn",
            "-ac",
            "1",
            "-ar",
            &SAMPLE_RATE.to_string(),
            "-f",
            "s16le",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start ffmpeg: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no ffmpeg stdout")?;

    let mut windows: Vec<f32> = Vec::new();
    let (mut in_window, mut peak, mut total) = (0usize, 0f32, 0u64);
    let mut buf = vec![0u8; 64 * 1024];
    let mut carry: Option<u8> = None;
    loop {
        let n = stdout.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let mut bytes: Vec<u8> = Vec::with_capacity(n + 1);
        bytes.extend(carry.take());
        bytes.extend_from_slice(&buf[..n]);
        if bytes.len() % 2 == 1 {
            carry = bytes.pop();
        }
        for pair in bytes.as_chunks::<2>().0 {
            let s = i16::from_le_bytes(*pair);
            peak = peak.max((f32::from(s) / 32768.0).abs());
            total += 1;
            in_window += 1;
            if in_window == WINDOW {
                windows.push(peak);
                in_window = 0;
                peak = 0.0;
            }
        }
    }
    if in_window > 0 {
        windows.push(peak);
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() || total == 0 {
        return Err("ffmpeg could not decode any audio".into());
    }

    let mut peaks = reduce(&windows, TARGET_PEAKS);
    let max = peaks.iter().copied().fold(0.0, f32::max);
    if max > 0.0 {
        for p in &mut peaks {
            *p /= max;
        }
    }
    let rounded: Vec<f64> = peaks
        .iter()
        .map(|p| (f64::from(*p) * 1000.0).round() / 1000.0)
        .collect();
    Ok(json!({
        "version": 1,
        "duration": total as f64 / f64::from(SAMPLE_RATE),
        "peaks": rounded,
    })
    .to_string())
}

/// AAC in an MP4 container with the index up front, so playback starts immediately and seeks work.
pub fn make_proxy(ffmpeg_bin: &Path, src: &Path, dest: &Path) -> Result<(), String> {
    ffmpeg::run(
        ffmpeg_bin,
        &[
            OsStr::new("-i"),
            src.as_os_str(),
            OsStr::new("-vn"),
            OsStr::new("-c:a"),
            OsStr::new("aac"),
            OsStr::new("-b:a"),
            OsStr::new("160k"),
            OsStr::new("-movflags"),
            OsStr::new("+faststart"),
            dest.as_os_str(),
        ],
        Duration::from_secs(30 * 60),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduce_keeps_peaks() {
        let w = vec![0.1, 0.9, 0.2, 0.3, 0.05, 0.4];
        assert_eq!(reduce(&w, 3), vec![0.9, 0.3, 0.4]);
        assert_eq!(reduce(&w, 100), w);
    }

    #[test]
    fn extension_helpers() {
        assert!(browser_friendly("mp3") && !browser_friendly("wav") && !browser_friendly("aiff"));
        assert!(is_audio_ext("flac") && !is_audio_ext("png"));
    }

    fn sine(dir: &Path, secs: u32) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
        let bin = ffmpeg::MediaTools::detect().ffmpeg?;
        let wav = dir.join("tone.wav");
        ffmpeg::run(
            &bin,
            &[
                OsStr::new("-f"),
                OsStr::new("lavfi"),
                OsStr::new("-i"),
                OsStr::new(&format!("sine=frequency=440:duration={secs}")),
                wav.as_os_str(),
            ],
            Duration::from_secs(30),
        )
        .unwrap();
        Some((bin, wav))
    }

    #[test]
    fn waveform_of_a_sine_wave() {
        let dir = tempfile::tempdir().unwrap();
        let Some((bin, wav)) = sine(dir.path(), 4) else {
            return;
        };
        let v: serde_json::Value =
            serde_json::from_str(&waveform_json(&bin, &wav).unwrap()).unwrap();
        let duration = v["duration"].as_f64().unwrap();
        assert!((duration - 4.0).abs() < 0.1, "duration {duration}");
        let peaks = v["peaks"].as_array().unwrap();
        assert!(peaks.len() <= TARGET_PEAKS && peaks.len() >= 50);
        assert!(peaks
            .iter()
            .all(|p| (0.0..=1.0).contains(&p.as_f64().unwrap())));
        assert!(
            (peaks
                .iter()
                .map(|p| p.as_f64().unwrap())
                .fold(0.0, f64::max)
                - 1.0)
                .abs()
                < 1e-9,
            "normalized"
        );
    }

    #[test]
    fn waveform_of_non_audio_fails_cleanly() {
        let Some(bin) = ffmpeg::MediaTools::detect().ffmpeg else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let junk = dir.path().join("junk.wav");
        std::fs::write(&junk, b"not audio at all").unwrap();
        assert!(waveform_json(&bin, &junk).is_err());
    }

    #[test]
    fn proxy_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let Some((bin, wav)) = sine(dir.path(), 2) else {
            return;
        };
        let out = dir.path().join("proxy.m4a");
        make_proxy(&bin, &wav, &out).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 1000);
    }
}
