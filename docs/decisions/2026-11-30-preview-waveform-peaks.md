# How many peaks a waveform keeps

## Context

`docs/spec.md` §6 first sketched waveforms as "~2000 peaks" (now updated to match this). A fixed count is too coarse for a short hit
drawn wide and wasteful for nothing in particular on a long file. The browser draws as many bars as
its window is wide, from whichever peaks fall inside the visible range, so the stored peaks only
need to be fine enough for the widest, most zoomed-in view.

## Decision

- The number of peaks follows the audio, not the screen. Audio is decoded to mono 16-bit PCM at
  8 kHz; a file of up to `MAX_PEAKS` (16,384) samples keeps one peak per sample, and longer files are
  thinned only as far as needed to fit, taking the maximum of each group so transients survive.
- While decoding, peaks are collected at one-sample grain and neighbours are merged whenever the
  buffer fills, so memory stays bounded however long the file is.
- Peaks are scaled so the loudest is 1.0, keeping quiet material readable.
- The cap keeps one waveform's JSON around 100 KB.

## Consequences

- Short sounds stay detailed when zoomed; long ones cost no more than the cap.
- Changing the peak count invalidates stored waveforms; migration v12 dropped the old coarse ones,
  which are rebuilt the next time each file is viewed.

## Affected files

- `src/preview/audio.rs`: `MAX_PEAKS`, `SAMPLE_RATE`, `reduce`, `Peaks`, `waveform_text`
