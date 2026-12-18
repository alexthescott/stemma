# What a wav or mp3 conversion keeps from the source

## Context

People asked to turn a video into a wav or mp3, and one audio format into another (`docs/spec.md`
§6a). Converting by default should never quietly lower quality: the person shouldn't have to know
what bit depth or sample rate their source has.

## Decision

- **wav** keeps the source's sample rate and channels untouched, and picks the PCM format from the
  source: 8-bit stays 8-bit, up to 16 → 16-bit, up to 24 → 24-bit, more → 32-bit; float PCM stays
  float (32 or 64). Lossy sound (AAC, mp3, Opus, Vorbis) has no bit depth, so it is written at
  24-bit, which holds everything the decoder gives without the size of 32-bit float. Past 4 GB the
  file is written as RF64, which DAWs read.
- **mp3** is always 320 kbps CBR, the most the format allows. mp3 at that rate only holds 32, 44.1
  or 48 kHz and at most two channels, so those, and only those, are changed: rates of the 44.1 kHz
  family (22.05, 88.2, 176.4 kHz) become 44.1 kHz, others become 48 kHz, and more than two channels
  are mixed down to stereo. The dialog says this before anyone keeps the file.
- The first sound stream is the one converted; video, subtitles and data streams are dropped. Tags
  are copied (ID3v2.3 in an mp3, so older players read them).
- Converting a file to the format it already is isn't offered.

## Consequences

- A wav can be larger than needed for lossy sources (24-bit of a 128k AAC), which we accept for
  never losing anything.
- mp3 needs ffmpeg's LAME encoder. The packaged build has it (`packaging/ffmpeg/build.sh` links
  LAME 3.100, also LGPL, and the release workflow fails a build without it). A system ffmpeg
  without LAME answers mp3 requests with a plain refusal; wav always works.

## Affected files

- `src/preview/convert.rs`: `plan`, `wav_codec`, `mp3_rate`, `supports`
- `src/server/convert.rs`: the endpoints, the 12-hour hold, one conversion at a time
- `src/web/ts/convert.ts`: the dialog and its quality note
- `packaging/ffmpeg/build.sh`, `.github/workflows/release.yml`: LAME in the packaged ffmpeg
