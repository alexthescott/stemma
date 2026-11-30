//! Audio previews: waveform peaks (decode to mono PCM, downsample) and an AAC proxy.

use super::ffmpeg;
use crate::failure::Failure;
use serde_json::json;
use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SAMPLE_RATE: u32 = 8000;
/// The most peaks one waveform keeps (about 100 KB of JSON). The number of peaks follows the
/// audio, not the screen: a file of up to this many samples keeps one peak per sample, so a short
/// hit stays detailed when drawn wide, and longer files are thinned only as far as needed. The
/// browser draws as many bars as its window is wide, from whichever peaks fall inside it.
pub const MAX_PEAKS: usize = 16_384;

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
pub fn waveform_json(ffmpeg_bin: &Path, src: &Path) -> Result<String, Failure> {
    let child = Command::new(ffmpeg_bin)
        .args(["-nostdin", "-v", "error"])
        .args(ffmpeg::SAFE_INPUT)
        .arg("-i")
        .arg(src)
        .args([
            "-t",
            ffmpeg::MAX_MEDIA_SECS,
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
    let child = Arc::new(Mutex::new(child));
    let done = ffmpeg::watchdog(&child, Duration::from_secs(30 * 60));
    let mut stdout = child
        .lock()
        .map_err(|_| "ffmpeg handle poisoned")?
        .stdout
        .take()
        .ok_or("no ffmpeg stdout")?;

    let mut peaks = Peaks::new();
    read_samples(&mut stdout, &mut peaks)?;
    let status = child.lock().map_err(|_| "ffmpeg handle poisoned")?.wait();
    done.store(true, Ordering::Release);
    let status = status?;
    let (windows, total) = peaks.finish();
    if !status.success() || total == 0 {
        return Err("ffmpeg could not decode any audio".into());
    }
    Ok(waveform_text(&windows, total))
}

/// Feeds the little-endian 16-bit samples read from `pcm` to `peaks`.
fn read_samples(pcm: &mut impl Read, peaks: &mut Peaks) -> std::io::Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut carry: Option<u8> = None;
    loop {
        let n = pcm.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        let mut bytes: Vec<u8> = Vec::with_capacity(n + 1);
        bytes.extend(carry.take());
        bytes.extend_from_slice(&buf[..n]);
        if bytes.len() % 2 == 1 {
            carry = bytes.pop();
        }
        for pair in bytes.as_chunks::<2>().0 {
            peaks.add(i16::from_le_bytes(*pair));
        }
    }
}

/// The loudest sample in each window of a stream. Peaks are collected at the finest grain (one
/// sample) and coarsened by merging neighbours whenever the buffer fills, so memory stays
/// bounded however long the file is.
struct Peaks {
    windows: Vec<f32>,
    /// Samples per entry in `windows`.
    window_len: usize,
    in_window: usize,
    peak: f32,
    total: u64,
}

impl Peaks {
    fn new() -> Self {
        Peaks {
            windows: Vec::new(),
            window_len: 1,
            in_window: 0,
            peak: 0.0,
            total: 0,
        }
    }

    fn add(&mut self, sample: i16) {
        self.peak = self.peak.max((f32::from(sample) / 32768.0).abs());
        self.total += 1;
        self.in_window += 1;
        if self.in_window == self.window_len {
            self.windows.push(self.peak);
            self.in_window = 0;
            self.peak = 0.0;
            if self.windows.len() >= 2 * MAX_PEAKS {
                self.windows = self
                    .windows
                    .chunks(2)
                    .map(|c| c.iter().copied().fold(0.0, f32::max))
                    .collect();
                self.window_len *= 2;
            }
        }
    }

    /// The windows (a partial last one included) and how many samples there were.
    fn finish(mut self) -> (Vec<f32>, u64) {
        if self.in_window > 0 {
            self.windows.push(self.peak);
        }
        (self.windows, self.total)
    }
}

/// The waveform JSON for `windows` of `total` samples: at most [`MAX_PEAKS`] peaks, rounded,
/// scaled so the loudest is 1.0.
fn waveform_text(windows: &[f32], total: u64) -> String {
    let mut peaks = reduce(windows, MAX_PEAKS);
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
    json!({
        "version": 2,
        "duration": total as f64 / f64::from(SAMPLE_RATE),
        "peaks": rounded,
    })
    .to_string()
}

/// Longest tag value we keep (tags are untrusted text from inside the file).
const MAX_TAG_LEN: usize = 200;

/// Pulls the interesting fields out of `ffprobe -print_format json` output.
pub fn summarize_probe(raw: &[u8]) -> Result<String, Failure> {
    let v: serde_json::Value = serde_json::from_slice(raw)?;
    let streams = v["streams"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let a = streams
        .iter()
        .find(|s| s["codec_type"] == "audio")
        .ok_or("no audio stream found")?;
    let num = |x: &serde_json::Value| -> Option<f64> {
        x.as_str()
            .and_then(|t| t.parse::<f64>().ok())
            .or_else(|| x.as_f64())
    };
    let fmt = &v["format"];
    let mut tags = serde_json::Map::new();
    for (key, val) in fmt["tags"].as_object().into_iter().flatten() {
        let key = key.to_lowercase();
        if matches!(
            key.as_str(),
            "title" | "artist" | "album" | "date" | "genre" | "comment" | "track" | "disc"
        ) {
            if let Some(t) = val.as_str() {
                let t: String = t.chars().take(MAX_TAG_LEN).collect();
                tags.insert(key, json!(t));
            }
        }
    }
    Ok(json!({
        "version": 1,
        "format": fmt["format_name"],
        "codec": a["codec_name"],
        "duration": num(&fmt["duration"]).or_else(|| num(&a["duration"])),
        "sample_rate": num(&a["sample_rate"]),
        "channels": a["channels"],
        "bits_per_sample": num(&a["bits_per_raw_sample"])
            .or_else(|| num(&a["bits_per_sample"]))
            .filter(|b| *b > 0.0),
        "bit_rate": num(&fmt["bit_rate"]).or_else(|| num(&a["bit_rate"])),
        "tags": tags,
    })
    .to_string())
}

/// Runs ffprobe on `src` and returns the metadata JSON text.
pub fn probe_json(ffprobe_bin: &Path, src: &Path) -> Result<String, Failure> {
    let child = Command::new(ffprobe_bin)
        .args(["-v", "error"])
        .args(ffmpeg::SAFE_INPUT)
        .args(["-print_format", "json", "-show_format", "-show_streams"])
        .arg(src)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start ffprobe: {e}"))?;
    let child = Arc::new(Mutex::new(child));
    let done = ffmpeg::watchdog(&child, Duration::from_secs(60));
    let stdout = child
        .lock()
        .map_err(|_| "ffprobe handle poisoned")?
        .stdout
        .take()
        .ok_or("no ffprobe stdout")?;
    // Metadata is small; a file that makes ffprobe print megabytes is not worth reading.
    let mut raw = Vec::new();
    let read = stdout.take(4 << 20).read_to_end(&mut raw);
    let status = child.lock().map_err(|_| "ffprobe handle poisoned")?.wait();
    done.store(true, Ordering::Release);
    read?;
    if !status.is_ok_and(|s| s.success()) {
        return Err("ffprobe could not read this file".into());
    }
    summarize_probe(&raw)
}

/// AAC in an MP4 container with the index up front, so playback starts immediately and seeks work.
pub fn make_proxy(ffmpeg_bin: &Path, src: &Path, dest: &Path) -> Result<(), Failure> {
    ffmpeg::run(
        ffmpeg_bin,
        &[
            OsStr::new(ffmpeg::SAFE_INPUT[0]),
            OsStr::new(ffmpeg::SAFE_INPUT[1]),
            OsStr::new("-i"),
            src.as_os_str(),
            OsStr::new("-t"),
            OsStr::new(ffmpeg::MAX_MEDIA_SECS),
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
    fn peaks_keep_the_loudest_sample_of_each_window_and_stay_bounded() {
        let mut p = Peaks::new();
        let n = i64::try_from(5 * MAX_PEAKS + 3).unwrap();
        for i in 0..n {
            p.add(if i == 1 { i16::MIN } else { 100 });
        }
        let (windows, total) = p.finish();
        assert_eq!(total, u64::try_from(n).unwrap());
        assert!(windows.len() < 2 * MAX_PEAKS, "{}", windows.len());
        assert_eq!(
            windows[0], 1.0,
            "the full-scale sample survives the merging"
        );
    }

    #[test]
    fn samples_split_across_reads_are_put_back_together() {
        // 0x7fff as two bytes, delivered one byte per read.
        struct OneByte(Vec<u8>);
        impl Read for OneByte {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                buf[0] = self.0.remove(0);
                Ok(1)
            }
        }
        let mut p = Peaks::new();
        read_samples(&mut OneByte(vec![0xff, 0x7f]), &mut p).unwrap();
        let (windows, total) = p.finish();
        assert_eq!(total, 1);
        assert!((windows[0] - 32767.0 / 32768.0).abs() < 1e-6);
    }

    #[test]
    fn reduce_keeps_peaks() {
        let w = vec![0.1, 0.9, 0.2, 0.3, 0.05, 0.4];
        assert_eq!(reduce(&w, 3), vec![0.9, 0.3, 0.4]);
        assert_eq!(reduce(&w, 100), w);
    }

    #[test]
    fn a_short_sound_keeps_one_peak_per_sample() {
        let dir = tempfile::tempdir().unwrap();
        let Some((bin, wav)) = sine_secs(dir.path(), 0.25) else {
            return;
        };
        let v: serde_json::Value =
            serde_json::from_str(&waveform_json(&bin, &wav).unwrap()).unwrap();
        let n = v["peaks"].as_array().unwrap().len();
        // 0.25 s at 8 kHz is about 2000 samples; the old 50 ms windows gave 5 peaks.
        assert!((1900..=2100).contains(&n), "{n} peaks");
    }

    #[test]
    fn a_long_file_is_thinned_to_the_cap_not_below_it() {
        let dir = tempfile::tempdir().unwrap();
        let Some((bin, wav)) = sine_secs(dir.path(), 40.0) else {
            return;
        };
        let v: serde_json::Value =
            serde_json::from_str(&waveform_json(&bin, &wav).unwrap()).unwrap();
        let n = v["peaks"].as_array().unwrap().len();
        assert!(n > MAX_PEAKS / 2 && n <= MAX_PEAKS, "{n} peaks");
        assert_eq!(v["version"], 2);
    }

    #[test]
    fn extension_helpers() {
        assert!(browser_friendly("mp3") && !browser_friendly("wav") && !browser_friendly("aiff"));
        assert!(is_audio_ext("flac") && !is_audio_ext("png"));
    }

    fn sine(dir: &Path, secs: u32) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
        sine_secs(dir, f64::from(secs))
    }

    fn sine_secs(dir: &Path, secs: f64) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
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
        assert!(peaks.len() <= MAX_PEAKS && peaks.len() >= 50);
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
    fn probe_summary_picks_audio_fields_and_trims_tags() {
        let raw = serde_json::json!({
            "streams": [
                {"codec_type": "video", "codec_name": "mjpeg"},
                {"codec_type": "audio", "codec_name": "pcm_s24le", "sample_rate": "48000",
                 "channels": 2, "bits_per_raw_sample": "24"}
            ],
            "format": {"format_name": "wav", "duration": "12.5", "bit_rate": "2304000",
                "tags": {"TITLE": "x".repeat(500), "encoder": "ignored", "Artist": "Me", "track": "3/12", "DISC": "1/2"}}
        });
        let v: serde_json::Value =
            serde_json::from_str(&summarize_probe(raw.to_string().as_bytes()).unwrap()).unwrap();
        assert_eq!(v["codec"], "pcm_s24le");
        assert_eq!(v["sample_rate"], 48000.0);
        assert_eq!(v["bits_per_sample"], 24.0);
        assert_eq!(v["duration"], 12.5);
        assert_eq!(v["tags"]["title"].as_str().unwrap().len(), MAX_TAG_LEN);
        assert_eq!(v["tags"]["artist"], "Me");
        assert_eq!(v["tags"]["track"], "3/12");
        assert_eq!(v["tags"]["disc"], "1/2");
        assert!(v["tags"].get("encoder").is_none());
        assert!(summarize_probe(br#"{"streams":[],"format":{}}"#).is_err());
    }

    #[test]
    fn probe_of_a_real_file() {
        let dir = tempfile::tempdir().unwrap();
        let tools = ffmpeg::MediaTools::detect();
        let (Some(probe), Some((_, wav))) = (tools.ffprobe, sine(dir.path(), 2)) else {
            return;
        };
        let v: serde_json::Value =
            serde_json::from_str(&probe_json(&probe, &wav).unwrap()).unwrap();
        assert!((v["duration"].as_f64().unwrap() - 2.0).abs() < 0.1);
        assert!(v["sample_rate"].as_f64().unwrap() > 0.0);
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
