// One audio element for the whole app, living outside the page content so it keeps playing
// while you move between folders, files and projects. Pages attach views to it (the waveform
// player in the file viewer); a docked bar shows it whenever the current page is not.
import { h, fmtDuration } from './dom.js';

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
    track = { ...track, href: t.href, title: t.title };
    emit();
    return;
  }
  const wasPlaying = !audio.paused && !audio.ended;
  track = t;
  audio.src = t.src;
  if (wasPlaying) audio.play().catch(() => {});
  emit();
}

export function clearTrack() {
  audio.pause();
  audio.removeAttribute('src');
  audio.load();
  track = null;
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
  const bar = h('div', { class: 'dock-bar', role: 'slider', 'aria-label': 'Seek' }, fill);
  bar.addEventListener('click', (ev) => {
    const r = bar.getBoundingClientRect();
    if (audio.duration) audio.currentTime = Math.min(1, Math.max(0, (ev.clientX - r.left) / r.width)) * audio.duration;
  });
  const close = h('button', { type: 'button', class: 'button small', 'aria-label': 'Stop and close player', onclick: clearTrack }, '✕');
  const dock = h('div', { class: 'dock', hidden: true, role: 'region', 'aria-label': 'Now playing' }, play, h('div', { class: 'dock-main' }, title, bar), time, close);
  document.body.append(dock);

  const paint = () => {
    const d = audio.duration || 0;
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
