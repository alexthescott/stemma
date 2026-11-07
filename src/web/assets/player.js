// One audio element for the whole app, living outside the page content so it keeps playing
// while you move between folders, files and projects. Pages attach views to it (the waveform
// player in the file viewer); a docked bar shows it whenever the current page is not.
import { h, fmtDuration } from './dom.js';
import { visibleBars } from './wavemath.js';

export const audio = h('audio', { preload: 'metadata' });
let track = null; // { key, title, src, href }
const listeners = new Set();
const emit = () => listeners.forEach((fn) => fn());

export const getTrack = () => track;
export const onChange = (fn) => { listeners.add(fn); return () => listeners.delete(fn); };

/** Make `t` the current track. The same track again changes nothing (position and play state stay).
 *  A different one replaces it, and starts playing if something was already playing. */
export function loadTrack(t) {
  if (track && track.key === t.key) {
    track = { ...track, href: t.href, title: t.title, peaks: t.peaks || track.peaks };
    syncMediaSession();
    emit();
    return;
  }
  const wasPlaying = !audio.paused && !audio.ended;
  track = { ...t, ...knownInfo.get(t.key) };
  audio.src = t.src;
  if (wasPlaying) audio.play().catch(() => {});
  syncMediaSession();
  emit();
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
    seekto: (d) => { if (d && Number.isFinite(d.seekTime)) audio.currentTime = d.seekTime; },
  };
  for (const [name, fn] of Object.entries(handlers)) {
    try { navigator.mediaSession.setActionHandler(name, fn); } catch { /* not supported here */ }
  }
}

export function clearTrack() {
  audio.pause();
  audio.removeAttribute('src');
  audio.load();
  track = null;
  syncMediaSession();
  emit();
}

let dockRefresh = () => {};
/** Call after the page content changes: the dock hides itself while the page shows the same track. */
export const refreshDock = () => dockRefresh();

export function mountDock() {
  const play = h('button', { type: 'button', class: 'button primary round', 'aria-label': 'Play', onclick: () => { if (audio.paused) audio.play().catch(() => {}); else audio.pause(); } }, '▶');
  const title = h('a', { class: 'dock-title', href: '#/' });
  const time = h('span', { class: 'time' }, '0:00');
  const fill = h('div', { class: 'dock-fill' });
  // The waveform of what is playing, played part in the highlight; flat bar if there are no peaks.
  const wave = h('canvas', { class: 'dock-wave', 'aria-hidden': 'true' });
  const bar = h('div', { class: 'dock-bar', role: 'slider', 'aria-label': 'Seek' }, wave, fill);
  bar.addEventListener('click', (ev) => {
    const r = bar.getBoundingClientRect();
    if (audio.duration) audio.currentTime = Math.min(1, Math.max(0, (ev.clientX - r.left) / r.width)) * audio.duration;
  });
  const close = h('button', { type: 'button', class: 'button small', 'aria-label': 'Stop and close player', onclick: clearTrack }, '✕');
  const dock = h('div', { class: 'dock', hidden: true, role: 'region', 'aria-label': 'Now playing' }, play, h('div', { class: 'dock-main' }, title, bar), time, close);
  document.body.append(dock);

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
  };
  const refresh = () => {
    const shown = track && ![...document.querySelectorAll('.player[data-key]')].some((p) => p.dataset.key === track.key);
    dock.hidden = !shown;
    document.body.classList.toggle('has-dock', !!shown);
    if (track) { title.textContent = track.title; title.setAttribute('href', track.href || '#/'); }
    const playing = !audio.paused && !audio.ended;
    play.textContent = playing ? '❚❚' : '▶';
    play.setAttribute('aria-label', playing ? 'Pause' : 'Play');
    paint();
  };
  for (const ev of ['play', 'pause', 'ended']) audio.addEventListener(ev, refresh);
  for (const ev of ['timeupdate', 'loadedmetadata', 'durationchange']) audio.addEventListener(ev, paint);
  onChange(refresh);
  dockRefresh = refresh;
  refresh();
}
