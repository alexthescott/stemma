// One bar per BAR_PX, each the loudest peak in its slice of the visible window, so detail follows
// the zoom, not the track's length. wavepaint.ts draws; waveinput.ts reads the pointer and keys.
import { h, fmtDuration } from './dom.js';
import { audio, autoNextButton, resume, stepButton } from './player.js';
import { maxZoom as zoomLimit, clampWindow, zoomWindow } from './wavemath.js';
import { barsAcross, createPainter, followPlayhead } from './wavepaint.js';
import { attachWaveInput } from './waveinput.js';
import type { WaveView } from './waveinput.js';

export type WaveformView = HTMLDivElement & {
  /** Marks for comments: one per place, a count where they crowd; `onPick` gets the first's id. */
  setMarks(marks: { id: string; atMs: number; label: string }[], onPick: (id: string) => void): void;
  /** Set by the comments panel: a long press on the waveform asks for a comment at that second. */
  onCommentAt?: (seconds: number) => void;
  setStatus(text: string): void;
  setLoading(on: boolean): void;
  setData(data: { peaks: number[]; duration: number }): void;
};

// Drives the app-wide audio element (player.ts), which outlives this view. With `peaks` null it
// takes its final size and keeps its controls inert until `setData` or `setStatus`.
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
  // `timeupdate` fires only a few times a second: redraw every frame while playing so the playhead glides.
  let raf = 0;
  const tick = () => {
    raf = 0;
    draw(false);
    if (!audio.paused && !audio.ended && wrap.isConnected) raf = requestAnimationFrame(tick);
  };
  const kick = () => { if (!raf) raf = requestAnimationFrame(tick); };
  for (const ev of ['play', 'playing']) on(audio, ev, kick);

  // As fractions of the whole file.
  const view: WaveView = { start: 0, len: 1, dragging: false };
  const bars = () => barsAcross(canvas.clientWidth);
  const maxZoom = () => zoomLimit(peaks.length, bars());
  const clampView = () => { const win = clampWindow(view.start, view.len, maxZoom()); view.start = win.start; view.len = win.len; };
  const zoomAt = (factor: number, anchor: number, ratio: number) => {
    const win = zoomWindow({ start: view.start, len: view.len }, factor, anchor, ratio, maxZoom());
    view.start = win.start; view.len = win.len;
    draw();
  };
  const playheadFrac = () => (totalDur() ? audio.currentTime / totalDur() : 0);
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
  const markRow = h('div', { class: 'wave-marks', role: 'group', 'aria-label': 'Comments on the waveform' });
  const wrap = h('div', { class: 'player', 'data-key': key }, canvas, markRow, controls) as WaveformView;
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

  let drawn = '';
  /** `always` false: only when something would look different (a playing track asks every frame). */
  function draw(always = true) {
    if (attached && !wrap.isConnected) { ac.abort(); return; }
    if (!ready) { painter.placeholder(painter.begin(), { loading: loading_, status: currentStatus }); time.textContent = '\u2013'; drawMarks(); return; }
    const dur = totalDur();
    const progress = playheadFrac();
    for (const b of [zoomIn, zoomOut, zoomFit]) b.disabled = maxZoom() < 2;
    clampView();
    // While playing zoomed in, the waveform scrolls under the playhead.
    if (view.len < 1 && !audio.paused && !view.dragging) {
      view.start = followPlayhead(view.start, view.len, progress, peaks.length, bars());
      clampView();
    }
    const px = canvas.clientWidth * (window.devicePixelRatio || 1);
    const sig = [view.start, view.len, Math.round(((progress - view.start) / view.len) * px), px, canvas.clientHeight, dur, currentStatus].join();
    if (!always && sig === drawn) return;
    drawn = sig;
    painter.wave(painter.begin(), { peaks, viewStart: view.start, viewLen: view.len, progress, hasDuration: !!dur, status: currentStatus });
    time.textContent = `${fmtTime(audio.currentTime, dur)} / ${fmtTime(dur, dur)}`;
    canvas.setAttribute('aria-valuemin', '0');
    canvas.setAttribute('aria-valuemax', String(Math.round(dur)));
    canvas.setAttribute('aria-valuenow', String(Math.round(audio.currentTime)));
    canvas.setAttribute('aria-valuetext', `${fmtTime(audio.currentTime, dur)} of ${fmtTime(dur, dur)}`);
    drawMarks();
  }

  // Comment marks sit in a row under the canvas, at the comment's place in the visible window. Marks
  // within a few pixels of each other become one, with a count.
  let marks: { id: string; atMs: number; label: string }[] = [];
  let pick: (id: string) => void = () => {};
  let marksSig = '';
  function drawMarks() {
    const dur = totalDur();
    const width = canvas.clientWidth;
    // draw() runs every frame while playing: rebuilding the buttons would drop a tap or the focus.
    const sig = JSON.stringify([marks, view.start, view.len, width, dur]);
    if (sig === marksSig) return;
    marksSig = sig;
    if (!dur || !width || !marks.length) { markRow.replaceChildren(); return; }
    const groups: { x: number; items: typeof marks }[] = [];
    for (const m of [...marks].sort((a, b) => a.atMs - b.atMs)) {
      const frac = (m.atMs / 1000 / dur - view.start) / view.len;
      if (frac < 0 || frac > 1) continue;
      const x = frac * width;
      const last = groups[groups.length - 1];
      if (last && x - last.x < 14) last.items.push(m); else groups.push({ x, items: [m] });
    }
    markRow.replaceChildren(...groups.map((g) => {
      const first = g.items[0];
      const b = h('button', { type: 'button', class: 'wave-mark', style: { left: `${(g.x / width) * 100}%` },
        title: g.items.map((m) => m.label).join('\n'), 'aria-label': g.items.length > 1 ? `${g.items.length} comments near here` : first.label },
        g.items.length > 1 ? String(g.items.length) : '');
      b.addEventListener('click', () => pick(first.id));
      return b;
    }));
  }
  wrap.setMarks = (m, onPick) => { marks = m; pick = onPick; drawMarks(); };
  // A long press (no movement) asks for a comment at that point.
  let press = 0;
  let pressAt = { x: 0, y: 0 };
  on(canvas, 'pointerdown', (e: PointerEvent) => {
    pressAt = { x: e.clientX, y: e.clientY };
    window.clearTimeout(press);
    press = window.setTimeout(() => {
      const dur = totalDur();
      if (!ready || !dur || !wrap.onCommentAt) return;
      const box = canvas.getBoundingClientRect();
      const ratio = Math.min(1, Math.max(0, (pressAt.x - box.left) / box.width));
      wrap.onCommentAt((view.start + ratio * view.len) * dur);
    }, 600);
  });
  on(canvas, 'pointermove', (e: PointerEvent) => { if (Math.hypot(e.clientX - pressAt.x, e.clientY - pressAt.y) > 6) window.clearTimeout(press); });
  for (const ev of ['pointerup', 'pointercancel', 'pointerleave']) on(canvas, ev, () => window.clearTimeout(press));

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
    wrap.dispatchEvent(new Event('stemma-wave-ready', { bubbles: true }));
  };

  on(audio, 'timeupdate', () => draw());
  on(audio, 'loadedmetadata', () => draw());
  on(window, 'resize', () => draw());
  on(window, 'stemma-theme', () => draw());
  requestAnimationFrame(() => { attached = true; sync(); draw(); if (!audio.paused) kick(); startLoading(); });
  return wrap;
}
