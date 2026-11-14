// Audio player with a clickable waveform drawn on a canvas.
//
// The waveform shows a *window* of the file. By default the window is the whole file; zooming
// narrows it. The number of bars is however many fit across the canvas (one per BAR_PX), and each
// bar is the loudest of the peaks that fall inside its slice of the window, so detail follows
// the window rather than the length of the audio: a short hit fills the canvas with many thin
// bars, and zooming into a long track reveals finer peaks until the data runs out.
// This file is the player; wavepaint.ts draws it and waveinput.ts reads the pointer and keys.
import { h, fmtDuration } from './dom.js';
import { audio, autoNextButton, resume, stepButton } from './player.js';
import { maxZoom as zoomLimit, clampWindow, zoomWindow } from './wavemath.js';
import { barsAcross, createPainter, followPlayhead } from './wavepaint.js';
import { attachWaveInput } from './waveinput.js';
import type { WaveView } from './waveinput.js';

export type WaveformView = HTMLDivElement & {
  setStatus(text: string): void;
  /** Animates the placeholder while the waveform is being made or streamed in. */
  setLoading(on: boolean): void;
  setData(data: { peaks: number[]; duration: number }): void;
};

// Drives the app-wide audio element (see player.js); it keeps playing after this view is gone.
//
// It can be created before its data exists (`peaks` null): it then has its final size from the first
// paint, shows `status` over a flat placeholder, and keeps its controls inert, so nothing on the page
// moves when the waveform arrives. Call `setData` (after the track is loaded) to bring it to life,
// or `setStatus` to say why there is nothing to show.
export function waveformPlayer({ key, peaks = null!, duration = 0, status = '', loading = false }: { key: string; peaks?: number[]; duration?: number; status?: string; loading?: boolean }) {
  let ready = !!peaks;
  peaks = peaks || [];
  const ac = new AbortController();
  const on = (target: EventTarget, ev: string, fn: (ev: any) => void, opts?: AddEventListenerOptions) => target.addEventListener(ev, fn, { signal: ac.signal, ...opts });
  let attached = false; // set after first paint; from then on a detached view unhooks itself
  const canvas = h('canvas', { class: 'waveform', role: 'slider', tabindex: 0,
    'aria-label': 'Seek (arrow keys skip 5 seconds, or a tenth of a short clip; + and - zoom, 0 shows all)' });
  const painter = createPainter(canvas);
  const time = h('span', { class: 'time' }, '0:00');
  const totalDur = () => audio.duration || duration || 0;
  const skip = (d: number) => { audio.currentTime = Math.max(0, Math.min(totalDur(), audio.currentTime + d)); draw(); };
  const play = h('button', { type: 'button', class: 'button primary round', 'aria-label': 'Play', onclick: () => togglePlay() }, '▶');
  const togglePlay = () => { if (audio.paused) resume(); else audio.pause(); };
  const sync = () => {
    const playing = !audio.paused && !audio.ended;
    play.textContent = playing ? '❚❚' : '▶';
    play.setAttribute('aria-label', playing ? 'Pause' : 'Play');
  };
  for (const ev of ['play', 'pause', 'ended']) on(audio, ev, sync);
  // `timeupdate` only fires a few times a second, which makes the playhead move in steps. While
  // playing, redraw every frame so it glides; the loop stops by itself when playback does.
  let raf = 0;
  const tick = () => {
    raf = 0;
    draw();
    if (!audio.paused && !audio.ended && wrap.isConnected) raf = requestAnimationFrame(tick);
  };
  const kick = () => { if (!raf) raf = requestAnimationFrame(tick); };
  for (const ev of ['play', 'playing']) on(audio, ev, kick);

  // ---- the visible window, as fractions of the whole file ----
  const view: WaveView = { start: 0, len: 1, dragging: false };
  const bars = () => barsAcross(canvas.clientWidth);
  // Zoom stops where there is about one peak per bar: further in, there is nothing more to show.
  const maxZoom = () => zoomLimit(peaks.length, bars());
  const clampView = () => { const win = clampWindow(view.start, view.len, maxZoom()); view.start = win.start; view.len = win.len; };
  // Zoom by `factor` keeping the point at `anchor` (a fraction of the file) under `ratio` (0..1 across the canvas).
  const zoomAt = (factor: number, anchor: number, ratio: number) => {
    const win = zoomWindow({ start: view.start, len: view.len }, factor, anchor, ratio, maxZoom());
    view.start = win.start; view.len = win.len;
    draw();
  };
  const playheadFrac = () => (totalDur() ? audio.currentTime / totalDur() : 0);
  // Buttons and keys zoom around the playhead if it is on screen, else the middle of the view.
  const zoomCentered = (factor: number) => {
    const p = playheadFrac();
    const inView = p >= view.start && p <= view.start + view.len;
    const anchor = inView ? p : view.start + view.len / 2;
    zoomAt(factor, anchor, (anchor - view.start) / view.len);
  };
  const fit = () => { view.start = 0; view.len = 1; draw(); };

  const zoomIn = h('button', { type: 'button', class: 'button skip', 'aria-label': 'Zoom in', onclick: () => zoomCentered(2) }, '+');
  const zoomOut = h('button', { type: 'button', class: 'button skip', 'aria-label': 'Zoom out', onclick: () => zoomCentered(0.5) }, '−');
  const zoomFit = h('button', { type: 'button', class: 'button skip', 'aria-label': 'Show the whole file', onclick: fit }, 'fit');
  const zoomBox = h('div', { class: 'zoom' }, zoomOut, zoomIn, zoomFit);

  const controls = h('div', { class: 'player-controls', inert: !ready },
    stepButton(-1, ac.signal),
    h('button', { type: 'button', class: 'button skip', 'aria-label': 'Back 10 seconds', onclick: () => skip(-10) }, '−10'),
    play,
    h('button', { type: 'button', class: 'button skip', 'aria-label': 'Forward 10 seconds', onclick: () => skip(10) }, '+10'),
    stepButton(1, ac.signal),
    zoomBox,
    autoNextButton(ac.signal),
    time);
  const wrap = h('div', { class: 'player', 'data-key': key }, canvas, controls) as WaveformView;
  attachWaveInput(canvas, view, {
    signal: ac.signal, ready: () => ready, maxZoom, clamp: clampView, draw, zoomAt, zoomCentered, fit, skip, togglePlay,
    // Arrow keys skip 5 s, but never more than a tenth of a short clip.
    stepFor: (secs) => Math.min(secs, Math.max(0.05, totalDur() * 0.1)),
    seekInView: (ratio) => {
      const dur = totalDur();
      if (dur) audio.currentTime = (view.start + ratio * view.len) * dur;
      draw();
    },
  });

  // Short clips read better with hundredths of a second than as 0:00 / 0:01.
  const fmtTime = (t: number, dur: number) => (dur < 10 ? `${t.toFixed(2)}s` : fmtDuration(t));
  let currentStatus = status;
  let loading_ = loading;
  let loadRaf = 0;

  function draw() {
    if (attached && !wrap.isConnected) { ac.abort(); return; }
    const surface = painter.begin();
    if (!ready) { painter.placeholder(surface, { loading: loading_, status: currentStatus }); time.textContent = '\u2013'; return; }
    const dur = totalDur();
    const progress = playheadFrac();
    for (const b of [zoomIn, zoomOut, zoomFit]) b.disabled = maxZoom() < 2;
    clampView();
    // While playing zoomed in, the waveform scrolls under the playhead. (A seek to somewhere off
    // screen puts it back at that spot.)
    if (view.len < 1 && !audio.paused && !view.dragging) {
      view.start = followPlayhead(view.start, view.len, progress, peaks.length, bars());
      clampView();
    }
    painter.wave(surface, { peaks, viewStart: view.start, viewLen: view.len, progress, hasDuration: !!dur, status: currentStatus });
    time.textContent = `${fmtTime(audio.currentTime, dur)} / ${fmtTime(dur, dur)}`;
  }

  // While the waveform is on its way, a soft swell travels along the placeholder (see wavepaint.ts).
  const loadTick = () => {
    loadRaf = 0;
    if (!loading_ || ready || !wrap.isConnected) return;
    draw();
    loadRaf = requestAnimationFrame(loadTick);
  };
  const startLoading = () => { if (loading_ && !ready && !painter.still && !loadRaf) loadRaf = requestAnimationFrame(loadTick); };
  wrap.setStatus = (text) => { currentStatus = text; loading_ = false; draw(); };
  wrap.setLoading = (on) => { loading_ = on; if (on) startLoading(); else draw(); };
  wrap.setData = ({ peaks: p, duration: d }) => {
    peaks = p;
    duration = d;
    ready = true;
    loading_ = false;
    currentStatus = '';
    view.start = 0; view.len = 1;
    controls.removeAttribute('inert');
    draw();
  };

  on(audio, 'timeupdate', draw);
  on(audio, 'loadedmetadata', draw);
  on(window, 'resize', draw);
  on(window, 'stemma-theme', draw); // repaint in the new ink and highlight (see prefs.js)
  requestAnimationFrame(() => { attached = true; sync(); draw(); if (!audio.paused) kick(); startLoading(); });
  return wrap;
}
