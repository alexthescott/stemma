//! Converting a media file's sound to wav or mp3 at the best quality the source and format allow.
//! Why each setting: docs/decisions/2026-12-18-audio-conversion-quality.md.

use super::{audio, ffmpeg};
use crate::failure::Failure;
use serde::Deserialize;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Longest a conversion may run (six hours of sound decodes in minutes, so this only stops a hang).
const TIMEOUT: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Wav,
    Mp3,
}

impl Target {
    pub fn parse(name: &str) -> Option<Target> {
        match name {
            "wav" => Some(Target::Wav),
            "mp3" => Some(Target::Mp3),
            _ => None,
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Target::Wav => "wav",
            Target::Mp3 => "mp3",
        }
    }

    /// True when a file with extension `ext` is already this format, so converting is pointless.
    pub fn is_ext(self, ext: &str) -> bool {
        match self {
            Target::Wav => matches!(ext, "wav" | "wave"),
            Target::Mp3 => ext == "mp3",
        }
    }
}

/// What the conversion keeps from the source: read from ffprobe's summary.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Source {
    #[serde(default)]
    pub codec: Option<String>,
    #[serde(default)]
    pub sample_rate: Option<f64>,
    #[serde(default)]
    pub channels: Option<u32>,
    #[serde(default)]
    pub bits_per_sample: Option<f64>,
    #[serde(default)]
    pub duration: Option<f64>,
}

/// The sound of `src`, or a plain message when it has none ffmpeg can read.
pub fn probe(ffprobe: &Path, src: &Path) -> Result<Source, Failure> {
    let json = audio::probe_json(ffprobe, src).map_err(|e| {
        if e.to_string().contains("no audio stream") {
            Failure::from("this file has no sound to convert")
        } else {
            e
        }
    })?;
    Ok(serde_json::from_str(&json)?)
}

/// The PCM codec for a wav that loses nothing the source has.
fn wav_codec(src: &Source) -> &'static str {
    let codec = src.codec.as_deref().unwrap_or("");
    if codec.starts_with("pcm_f64") {
        return "pcm_f64le";
    }
    if codec.starts_with("pcm_f") {
        return "pcm_f32le";
    }
    // Rounded to whole numbers before matching: ffprobe reports these as text.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    match src.bits_per_sample.map(|b| b.round() as u32) {
        Some(1..=8) => "pcm_u8",
        Some(9..=16) => "pcm_s16le",
        Some(17..=24) => "pcm_s24le",
        Some(25..) => "pcm_s32le",
        // Lossy sound (AAC, mp3, Opus) has no bit depth: 24-bit keeps all the decoder gives.
        _ => "pcm_s24le",
    }
}

/// mp3 only holds 32, 44.1 or 48 kHz at 320k: keep a rate it holds, otherwise the nearest of the
/// same family (88.2 → 44.1, 96 → 48).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn mp3_rate(src: &Source) -> Option<u32> {
    let rate = src.sample_rate.map(|r| r.round() as u32)?;
    match rate {
        32_000 | 44_100 | 48_000 => None,
        r if r % 11_025 == 0 => Some(44_100),
        _ => Some(48_000),
    }
}

/// The ffmpeg arguments after the input: the first sound stream only, tags kept, nothing else.
pub fn plan(target: Target, src: &Source) -> Vec<String> {
    let mut args: Vec<String> = ["-t", ffmpeg::MAX_MEDIA_SECS, "-map", "0:a:0"]
        .iter()
        .chain(&["-map_metadata", "0", "-vn", "-sn", "-dn"])
        .map(|s| (*s).to_owned())
        .collect();
    match target {
        Target::Wav => {
            // Past 4 GB a plain wav header overflows; RF64 is what DAWs read then.
            args.extend(["-c:a", wav_codec(src), "-rf64", "auto", "-f", "wav"].map(String::from));
        }
        Target::Mp3 => {
            args.extend(["-c:a", "libmp3lame", "-b:a", "320k"].map(String::from));
            if let Some(rate) = mp3_rate(src) {
                args.extend(["-ar".to_owned(), rate.to_string()]);
            }
            if src.channels.is_some_and(|c| c > 2) {
                args.extend(["-ac", "2"].map(String::from));
            }
            args.extend(["-id3v2_version", "3", "-f", "mp3"].map(String::from));
        }
    }
    args
}

/// Whether this ffmpeg can make `target`. Release builds of ffmpeg may lack the mp3 encoder.
pub fn supports(ffmpeg_bin: &Path, target: Target) -> bool {
    static MP3: OnceLock<bool> = OnceLock::new();
    match target {
        Target::Wav => true,
        Target::Mp3 => *MP3.get_or_init(|| {
            ffmpeg::run(
                ffmpeg_bin,
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc",
                    "-t",
                    "0.05",
                    "-c:a",
                    "libmp3lame",
                    "-f",
                    "null",
                    "-",
                ]
                .map(OsStr::new),
                Duration::from_secs(20),
            )
            .is_ok()
        }),
    }
}

/// Writes `dest` from `src`; `progress` follows the microseconds of sound written.
pub fn convert(
    ffmpeg_bin: &Path,
    src: &Path,
    dest: &Path,
    target: Target,
    source: &Source,
    progress: Arc<AtomicU64>,
) -> Result<(), Failure> {
    let planned = plan(target, source);
    let mut args: Vec<&OsStr> = vec![
        ffmpeg::SAFE_INPUT[0].as_ref(),
        ffmpeg::SAFE_INPUT[1].as_ref(),
        "-i".as_ref(),
        src.as_os_str(),
    ];
    args.extend(planned.iter().map(OsStr::new));
    args.push(dest.as_os_str());
    ffmpeg::run_reporting(ffmpeg_bin, &args, TIMEOUT, Some(progress))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn src(codec: &str, rate: f64, channels: u32, bits: Option<f64>) -> Source {
        Source {
            codec: Some(codec.into()),
            sample_rate: Some(rate),
            channels: Some(channels),
            bits_per_sample: bits,
            duration: Some(1.0),
        }
    }

    fn after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        let i = args.iter().position(|a| a == flag)?;
        args.get(i + 1).map(String::as_str)
    }

    #[test]
    fn wav_keeps_the_source_bit_depth_and_lossy_becomes_24_bit() {
        let cases = [
            (src("pcm_s16le", 44_100.0, 2, Some(16.0)), "pcm_s16le"),
            (src("flac", 96_000.0, 2, Some(24.0)), "pcm_s24le"),
            (src("alac", 48_000.0, 2, Some(32.0)), "pcm_s32le"),
            (src("pcm_f32le", 48_000.0, 2, Some(32.0)), "pcm_f32le"),
            (src("pcm_f64be", 48_000.0, 2, Some(64.0)), "pcm_f64le"),
            (src("aac", 48_000.0, 2, None), "pcm_s24le"),
            (src("mp3", 44_100.0, 2, None), "pcm_s24le"),
        ];
        for (source, codec) in cases {
            let args = plan(Target::Wav, &source);
            assert_eq!(after(&args, "-c:a"), Some(codec), "{source:?}");
            // Sample rate and channels are never touched for wav.
            assert!(!args.iter().any(|a| a == "-ar" || a == "-ac"), "{args:?}");
        }
    }

    #[test]
    fn mp3_is_320k_and_only_resamples_or_downmixes_what_mp3_cannot_hold() {
        let a = plan(Target::Mp3, &src("pcm_s24le", 48_000.0, 2, Some(24.0)));
        assert_eq!(after(&a, "-b:a"), Some("320k"));
        assert!(!a.iter().any(|x| x == "-ar" || x == "-ac"), "{a:?}");
        let b = plan(Target::Mp3, &src("pcm_s24le", 96_000.0, 6, Some(24.0)));
        assert_eq!(after(&b, "-ar"), Some("48000"));
        assert_eq!(after(&b, "-ac"), Some("2"));
        let c = plan(Target::Mp3, &src("flac", 88_200.0, 2, Some(24.0)));
        assert_eq!(after(&c, "-ar"), Some("44100"));
        let d = plan(Target::Mp3, &src("aac", 22_050.0, 1, None));
        assert_eq!(after(&d, "-ar"), Some("44100"));
    }

    #[test]
    fn only_the_first_sound_stream_and_its_tags_are_kept() {
        for t in [Target::Wav, Target::Mp3] {
            let args = plan(t, &Source::default());
            assert_eq!(after(&args, "-map"), Some("0:a:0"));
            assert_eq!(after(&args, "-map_metadata"), Some("0"));
            assert!(args.iter().any(|a| a == "-vn"));
        }
    }

    #[test]
    fn targets_parse_and_know_their_own_extensions() {
        assert_eq!(Target::parse("wav"), Some(Target::Wav));
        assert_eq!(Target::parse("mp3"), Some(Target::Mp3));
        assert_eq!(Target::parse("flac"), None);
        assert!(Target::Wav.is_ext("wav") && !Target::Wav.is_ext("aif"));
        assert!(Target::Mp3.is_ext("mp3") && !Target::Mp3.is_ext("m4a"));
    }

    fn tools() -> Option<ffmpeg::MediaTools> {
        let t = ffmpeg::MediaTools::detect();
        (t.ffmpeg.is_some() && t.ffprobe.is_some()).then_some(t)
    }

    /// A short "video" (a test pattern) with 24-bit 96 kHz six-channel sound in a mov.
    fn movie(dir: &Path, bin: &Path) -> std::path::PathBuf {
        let out = dir.join("clip.mov");
        let ok = Command::new(bin)
            .args(["-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=64x64:rate=10:duration=1")
            .args(["-f", "lavfi", "-i"])
            .arg("sine=frequency=440:sample_rate=96000:duration=1")
            .args([
                "-filter_complex",
                "[1:a]pan=5.1|c0=c0|c1=c0|c2=c0|c3=c0|c4=c0|c5=c0[a]",
            ])
            .args([
                "-map",
                "0:v",
                "-map",
                "[a]",
                "-c:v",
                "mpeg4",
                "-c:a",
                "pcm_s24le",
            ])
            .arg(&out)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "could not make a test movie");
        out
    }

    #[test]
    fn a_movie_becomes_a_wav_with_its_sound_unchanged() {
        let Some(t) = tools() else { return };
        let dir = tempfile::tempdir().unwrap();
        let (bin, probe_bin) = (t.ffmpeg.unwrap(), t.ffprobe.unwrap());
        let input = movie(dir.path(), &bin);
        let source = probe(&probe_bin, &input).unwrap();
        let out = dir.path().join("clip.wav");
        let progress = Arc::new(AtomicU64::new(0));
        convert(&bin, &input, &out, Target::Wav, &source, progress.clone()).unwrap();
        let made = probe(&probe_bin, &out).unwrap();
        assert_eq!(made.codec.as_deref(), Some("pcm_s24le"));
        assert_eq!(made.sample_rate, Some(96_000.0));
        assert_eq!(made.channels, Some(6));
        assert!(progress.load(std::sync::atomic::Ordering::Relaxed) > 0);
    }

    #[test]
    fn a_movie_becomes_a_stereo_48k_mp3() {
        let Some(t) = tools() else { return };
        let bin = t.ffmpeg.unwrap();
        if !supports(&bin, Target::Mp3) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let probe_bin = t.ffprobe.unwrap();
        let input = movie(dir.path(), &bin);
        let source = probe(&probe_bin, &input).unwrap();
        let out = dir.path().join("clip.mp3");
        convert(&bin, &input, &out, Target::Mp3, &source, Arc::default()).unwrap();
        let made = probe(&probe_bin, &out).unwrap();
        assert_eq!(made.codec.as_deref(), Some("mp3"));
        assert_eq!(made.sample_rate, Some(48_000.0));
        assert_eq!(made.channels, Some(2));
    }

    #[test]
    fn a_silent_movie_is_refused_plainly() {
        let Some(t) = tools() else { return };
        let dir = tempfile::tempdir().unwrap();
        let (bin, probe_bin) = (t.ffmpeg.unwrap(), t.ffprobe.unwrap());
        let input = dir.path().join("silent.mov");
        assert!(Command::new(&bin)
            .args(["-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=64x64:rate=10:duration=1")
            .args(["-c:v", "mpeg4"])
            .arg(&input)
            .status()
            .is_ok_and(|s| s.success()));
        let err = probe(&probe_bin, &input).unwrap_err();
        assert_eq!(err.to_string(), "this file has no sound to convert");
    }
}
