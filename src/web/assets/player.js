// One audio element for the whole app, living outside the page content so it keeps playing
// while you move between folders, files and projects. Pages attach views to it (the waveform
// player in the file viewer); a docked bar shows it whenever the current page is not.
import { h, fmtDuration } from './dom.js';
import { visibleBars } from './wavemath.js';
import { orderQueue, neighbour } from './queue.js';

export const audio = h('audio', { preload: 'metadata' });
let track = null; // { key, title, src, href }
const listeners = new Set();
const emit = () => listeners.forEach((fn) => fn());

export const getTrack = () => track;
/** Calls `fn` whenever the track, the queue or the auto-next setting changes. Pass an AbortSignal to unhook it with a view. */
export const onChange = (fn, signal) => {
  listeners.add(fn);
  const off = () => listeners.delete(fn);
  signal?.addEventListener('abort', off, { once: true });
  return off;
};

/** Make `t` the current track. The same track again changes nothing (position and play state stay).
 *  A different one replaces it, and starts playing if something was already playing. */
export function loadTrack(t, { play = false } = {}) {
  if (track && track.key === t.key) {
    track = { ...track, href: t.href, title: t.title, peaks: t.peaks || track.peaks };
    syncMediaSession();
    emit();
    return;
  }
  const wasPlaying = !audio.paused && !audio.ended;
  track = { ...t, ...knownInfo.get(t.key) };
  audio.src = t.src;
  if (wasPlaying || play) audio.play().catch(() => {});
  syncMediaSession();
  emit();
}

// ---- the queue: the audio files of the folder being viewed, in album order ----
const AUTO_KEY = 'stemma.autoNext';
const TAG_FETCH_LIMIT = 100; // a folder of hundreds of samples is not an album: name order, no tag lookups
const RESTART_AFTER = 3;     // "previous" restarts the track when it is further in than this many seconds
let autoNext = true;
try { autoNext = localStorage.getItem(AUTO_KEY) !== 'off'; } catch { /* storage blocked: keep the default */ }
let queue = [];     // [{ key, path, title, href, load }] in play order
let queueId = '';
let queueSeq = 0;

export const getAutoNext = () => autoNext;
export function setAutoNext(on) {
  autoNext = !!on;
  try { localStorage.setItem(AUTO_KEY, autoNext ? 'on' : 'off'); } catch { /* storage blocked */ }
  emit();
}
export const hasNext = () => !!(track && neighbour(queue, track.key, 1));
export const hasPrevious = () => !!track; // on the first track, "previous" restarts it

/**
 * Offer `items` ([{ key, path, title, href, load }], `load()` resolving to { src, peaks? }) as the queue.
 * `fetchTags(item)` resolves to a file's tags or null. The same `id` (same folder of the same version)
 * again changes nothing. The queue is usable at once in name order, then re-sorted by disc and track
 * tag when the tags have arrived.
 */
export function setQueue(id, items, fetchTags) {
  if (id === queueId) return;
  queueId = id;
  queue = orderQueue(items);
  const seq = ++queueSeq;
  emit();
  syncMediaSession();
  if (!fetchTags || items.length < 2 || items.length > TAG_FETCH_LIMIT) return;
  Promise.all(items.map((it) => Promise.resolve(fetchTags(it)).catch(() => null))).then((all) => {
    if (seq !== queueSeq) return;
    const tags = new Map();
    items.forEach((it, i) => {
      if (!all[i]) return;
      tags.set(it.path, all[i]);
      setTrackInfo(it.key, { tagTitle: all[i].title, artist: all[i].artist, album: all[i].album });
    });
    queue = orderQueue(items, tags);
    emit();
    syncMediaSession();
  });
}

/** Play the next (step 1) or previous (step -1) track of the queue. Returns false if there is none. */
export async function step(delta) {
  if (!track) return false;
  if (delta < 0 && audio.currentTime > RESTART_AFTER) { audio.currentTime = 0; return true; }
  const from = track.key;
  let to = neighbour(queue, from, delta);
  if (!to) return false;
  const onPage = [...document.querySelectorAll('.player[data-key]')].some((p) => p.dataset.key === from);
  let loaded = null;
  // A track that can't be prepared is skipped, so one bad file doesn't end the album.
  while (to) {
    try { loaded = await to.load(); } catch { loaded = null; }
    if (loaded || !track || track.key !== from) break;
    to = neighbour(queue, to.key, delta);
  }
  if (!to || !loaded || !track || track.key !== from) return false; // failed, or you moved on while it loaded
  loadTrack({ key: to.key, title: to.title, src: loaded.src, href: to.href, peaks: loaded.peaks }, { play: true });
  // If the page was showing the track that just changed, move it along (without a history entry per song).
  if (onPage && to.href && location.hash !== to.href) {
    history.replaceState(null, '', to.href);
    window.dispatchEvent(new HashChangeEvent('hashchange'));
  }
  return true;
}

audio.addEventListener('ended', () => { if (autoNext) step(1); });
// A track that fails to play (a proxy that could not be built, a file the browser can't decode)
// never reaches 'ended', so move on from it rather than going quiet.
audio.addEventListener('error', () => { if (autoNext && track && audio.getAttribute('src')) step(1); });

/** A button that switches auto-next on and off. */
export function autoNextButton(signal) {
  const b = h('button', { type: 'button', class: 'button small auto-next', title: 'Play the next track when this one ends',
    onclick: () => setAutoNext(!autoNext) });
  const paint = () => {
    b.textContent = `auto-next ${autoNext ? 'on' : 'off'}`;
    b.setAttribute('aria-pressed', String(autoNext));
  };
  paint();
  onChange(paint, signal);
  return b;
}

/** Previous (-1) or next (1) track button; inert when there is none. */
export function stepButton(delta, signal, cls = 'button skip') {
  const b = h('button', { type: 'button', class: cls, 'aria-label': delta < 0 ? 'Previous track' : 'Next track', onclick: () => { step(delta); } }, delta < 0 ? '|\u25C0\uFE0E' : '\u25B6\uFE0E|');
  const paint = () => { b.disabled = !(delta < 0 ? hasPrevious() : hasNext()); };
  paint();
  onChange(paint, signal);
  return b;
}

/** Add what the file's tags say (title, artist, album) to the current track, if `key` is still it. */
export function setTrackInfo(key, info) {
  knownInfo.set(key, info);
  if (!track || track.key !== key) return;
  track = { ...track, ...info };
  syncMediaSession();
}
const knownInfo = new Map(); // tags can arrive before the track is loaded

// Lock screen, control center and headphone buttons: show the tags and let them drive the one audio element.
function syncMediaSession() {
  if (!('mediaSession' in navigator) || typeof MediaMetadata === 'undefined') return;
  // The lock screen only shows skip buttons that have a handler.
  try {
    navigator.mediaSession.setActionHandler('nexttrack', hasNext() ? () => { step(1); } : null);
    navigator.mediaSession.setActionHandler('previoustrack', hasPrevious() ? () => { step(-1); } : null);
  } catch { /* not supported here */ }
  if (!track) { navigator.mediaSession.metadata = null; return; }
  navigator.mediaSession.metadata = new MediaMetadata({
    title: track.tagTitle || track.title,
    artist: track.artist || '',
    album: track.album || '',
    artwork: track.artwork || [],
  });
}

if ('mediaSession' in navigator) {
  const handlers = {
    play: () => audio.play().catch(() => {}),
    pause: () => audio.pause(),
    seekbackward: (d) => { audio.currentTime = Math.max(0, audio.currentTime - (d?.seekOffset || 10)); },
    seekforward: (d) => { audio.currentTime = Math.min(audio.duration || Infinity, audio.currentTime + (d?.seekOffset || 10)); },
    seekto: (d) => { if (d && Number.isFinite(d.seekTime)) { audio.currentTime = d.seekTime; syncPosition(); } },
  };
  for (const [name, fn] of Object.entries(handlers)) {
    try { navigator.mediaSession.setActionHandler(name, fn); } catch { /* not supported here */ }
  }
}

// iOS only draws a draggable scrubber on the lock screen once it is told the duration and position.
let lastPosSync = 0;
function syncPosition() {
  if (!('mediaSession' in navigator) || !navigator.mediaSession.setPositionState) return;
  const d = audio.duration;
  try {
    if (!track || !Number.isFinite(d) || d <= 0) { navigator.mediaSession.setPositionState(); return; }
    navigator.mediaSession.setPositionState({
      duration: d,
      playbackRate: audio.playbackRate || 1,
      position: Math.min(d, Math.max(0, audio.currentTime)),
    });
  } catch { /* not supported here */ }
}
for (const ev of ['loadedmetadata', 'durationchange', 'play', 'pause', 'seeked', 'ratechange', 'emptied']) {
  audio.addEventListener(ev, syncPosition);
}
// Re-sync now and then so the lock screen can't drift.
audio.addEventListener('timeupdate', () => {
  const now = Date.now();
  if (now - lastPosSync > 5000) { lastPosSync = now; syncPosition(); }
});

export function clearTrack() {
  audio.pause();
  audio.removeAttribute('src');
  audio.load();
  track = null;
  syncMediaSession();
  emit();
}

const PLAY = '\u25B6\uFE0E'; // \uFE0E: the text glyph, not iOS's colour emoji
let dockRefresh = () => {};
/** Call after the page content changes: the dock hides itself while the page shows the same track. */
export const refreshDock = () => dockRefresh();

export function mountDock() {
  const play = h('button', { type: 'button', class: 'button primary round', 'aria-label': 'Play', onclick: () => { if (audio.paused) audio.play().catch(() => {}); else audio.pause(); } }, PLAY);
  const title = h('a', { class: 'dock-title', href: '#/' });
  const time = h('span', { class: 'time' }, '0:00');
  const fill = h('div', { class: 'dock-fill' });
  // The waveform of what is playing, played part in the highlight; flat bar if there are no peaks.
  const wave = h('canvas', { class: 'dock-wave', 'aria-hidden': 'true' });
  const bar = h('div', { class: 'dock-bar', role: 'slider', 'aria-label': 'Seek' }, wave, fill);
  // Tap or drag to seek (touch scrubbing needs pointer capture), arrow keys for keyboards.
  const seekTo = (ev) => {
    const r = bar.getBoundingClientRect();
    if (audio.duration) audio.currentTime = Math.min(1, Math.max(0, (ev.clientX - r.left) / r.width)) * audio.duration;
  };
  bar.tabIndex = 0;
  bar.addEventListener('pointerdown', (ev) => { bar.setPointerCapture(ev.pointerId); seekTo(ev); });
  bar.addEventListener('pointermove', (ev) => { if (bar.hasPointerCapture(ev.pointerId)) seekTo(ev); });
  bar.addEventListener('keydown', (ev) => {
    const d = ev.key === 'ArrowRight' ? 5 : ev.key === 'ArrowLeft' ? -5 : 0;
    if (!d) return;
    ev.preventDefault();
    audio.currentTime = Math.max(0, Math.min(audio.duration || 0, audio.currentTime + d));
  });
  const close = h('button', { type: 'button', class: 'button small', 'aria-label': 'Stop and close player', onclick: clearTrack }, '✕');
  const dock = h('div', { class: 'dock', hidden: true, role: 'region', 'aria-label': 'Now playing' },
    stepButton(-1, undefined, 'button small'), play, stepButton(1, undefined, 'button small'),
    h('div', { class: 'dock-main' }, title, bar), time, autoNextButton(), close);
  document.body.append(dock);
  // The dock is one row on wide screens and two on phones; page content pads by whatever it measures.
  const syncHeight = () => document.body.style.setProperty('--dock-h', `${dock.offsetHeight}px`);
  new ResizeObserver(syncHeight).observe(dock);

  // Layout (bars, size) and colors are cached: they only change with the track, the dock's width or
  // the theme, not on every timeupdate. A repaint also only happens when the number of played bars moves.
  let wc = null; // { peaks, w, ht, bars, bw, played } cached layout
  let colors = null; // { ink, sig }; cleared when the theme or highlight changes
  new MutationObserver(() => { colors = null; wc = null; })
    .observe(document.documentElement, { attributes: true, attributeFilter: ['class', 'data-theme', 'style'] });
  const drawWave = (frac) => {
    const peaks = track?.peaks;
    wave.hidden = !peaks;
    bar.classList.toggle('has-wave', !!peaks);
    if (!peaks) { wc = null; return; }
    const dpr = window.devicePixelRatio || 1;
    const cw = wave.clientWidth;
    if (!wc || wc.peaks !== peaks || wc.cw !== cw || wc.dpr !== dpr) {
      const w = Math.max(1, Math.round(cw * dpr)), ht = Math.max(1, Math.round(wave.clientHeight * dpr));
      if (wave.width !== w || wave.height !== ht) { wave.width = w; wave.height = ht; }
      const step = Math.max(2, Math.round(3 * dpr));
      const bars = visibleBars(peaks, 0, 1, Math.floor(w / step));
      wc = { peaks, cw, dpr, w, ht, bars, bw: w / bars.length, played: -1 };
    }
    const playedBars = Math.floor(frac * wc.bars.length + 0.5);
    if (playedBars === wc.played) return; // nothing visible changed
    wc.played = playedBars;
    if (!colors) {
      const css = getComputedStyle(document.documentElement);
      colors = { ink: css.getPropertyValue('--ink').trim() || '#000', sig: css.getPropertyValue('--sig').trim() || '#f40' };
    }
    const { w, ht, bars, bw } = wc;
    const g = wave.getContext('2d');
    g.clearRect(0, 0, w, ht);
    for (const [fill, from, to] of [[colors.sig, 0, playedBars], [colors.ink, playedBars, bars.length]]) {
      g.fillStyle = fill;
      for (let i = from; i < to; i++) {
        const bh = Math.max(1, bars[i] * ht);
        g.fillRect(i * bw, (ht - bh) / 2, Math.max(1, bw - dpr), bh);
      }
    }
  };
  const paint = () => {
    const d = audio.duration || 0;
    drawWave(d ? audio.currentTime / d : 0);
    fill.style.width = d ? `${(audio.currentTime / d) * 100}%` : '0';
    time.textContent = `${fmtDuration(audio.currentTime)} / ${fmtDuration(d)}`;
    bar.setAttribute('aria-valuenow', String(Math.round(audio.currentTime)));
    bar.setAttribute('aria-valuemax', String(Math.round(d)));
  };
  const refresh = () => {
    const shown = track && ![...document.querySelectorAll('.player[data-key]')].some((p) => p.dataset.key === track.key);
    dock.hidden = !shown;
    document.body.classList.toggle('has-dock', !!shown);
    if (track) { title.textContent = track.title; title.setAttribute('href', track.href || '#/'); }
    const playing = !audio.paused && !audio.ended;
    play.textContent = playing ? '❚❚' : PLAY;
    play.setAttribute('aria-label', playing ? 'Pause' : 'Play');
    paint();
  };
  for (const ev of ['play', 'pause', 'ended']) audio.addEventListener(ev, refresh);
  for (const ev of ['timeupdate', 'loadedmetadata', 'durationchange']) audio.addEventListener(ev, paint);
  onChange(refresh);
  dockRefresh = refresh;
  refresh();
}
