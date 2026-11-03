// Audio player with a clickable waveform drawn on a canvas.
import { h, fmtDuration } from './dom.js';
import { audio } from './player.js';

// Drives the app-wide audio element (see player.js); it keeps playing after this view is gone.
export function waveformPlayer({ key, peaks, duration }) {
  const ac = new AbortController();
  const on = (target, ev, fn) => target.addEventListener(ev, fn, { signal: ac.signal });
  let attached = false; // set after first paint; from then on a detached view unhooks itself
  const canvas = h('canvas', { class: 'waveform', role: 'slider', tabindex: 0, 'aria-label': 'Seek (arrow keys skip 5 seconds)' });
  const time = h('span', { class: 'time' }, '0:00');
  const skip = (d) => { audio.currentTime = Math.max(0, Math.min(audio.duration || duration || 0, audio.currentTime + d)); draw(); };
  const play = h('button', { type: 'button', class: 'button primary round', 'aria-label': 'Play', onclick: () => { if (audio.paused) audio.play().catch(() => {}); else audio.pause(); } }, '\u25b6');
  const sync = () => {
    const playing = !audio.paused && !audio.ended;
    play.textContent = playing ? '\u275a\u275a' : '\u25b6';
    play.setAttribute('aria-label', playing ? 'Pause' : 'Play');
  };
  for (const ev of ['play', 'pause', 'ended']) on(audio, ev, sync);
  const controls = h('div', { class: 'player-controls' },
    h('button', { type: 'button', class: 'button skip', 'aria-label': 'Back 10 seconds', onclick: () => skip(-10) }, '\u221210'),
    play,
    h('button', { type: 'button', class: 'button skip', 'aria-label': 'Forward 10 seconds', onclick: () => skip(10) }, '+10'),
    time);
  const wrap = h('div', { class: 'player', 'data-key': key }, canvas, controls);
  canvas.addEventListener('keydown', (ev) => {
    if (ev.key === 'ArrowLeft') { skip(-5); ev.preventDefault(); }
    else if (ev.key === 'ArrowRight') { skip(5); ev.preventDefault(); }
    else if (ev.key === ' ') { play.click(); ev.preventDefault(); }
  });

  const style = getComputedStyle(document.documentElement);
  const color = (name, fallback) => style.getPropertyValue(name).trim() || fallback;

  function draw() {
    if (attached && !wrap.isConnected) { ac.abort(); return; }
    const dpr = window.devicePixelRatio || 1;
    const w = canvas.clientWidth || 600, hgt = canvas.clientHeight || 160;
    canvas.width = w * dpr;
    canvas.height = hgt * dpr;
    const ctx = canvas.getContext('2d');
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, w, hgt);
    const dur = audio.duration || duration || 0;
    const progress = dur ? audio.currentTime / dur : 0;
    // Dense bars (2 px pitch) for detail; each bar = max of its slice of peaks.
    const bars = Math.min(peaks.length, Math.floor(w / 2));
    const pitch = w / bars;
    const played = color('--accent', '#ff3d00');
    const unplayed = color('--wave', '#9a9a9a');
    for (let i = 0; i < bars; i++) {
      const from = Math.floor((i / bars) * peaks.length);
      const to = Math.max(from + 1, Math.floor(((i + 1) / bars) * peaks.length));
      let peak = 0;
      for (let j = from; j < to; j++) peak = Math.max(peak, peaks[j]);
      const barH = Math.max(2, peak * hgt);
      ctx.fillStyle = i / bars <= progress ? played : unplayed;
      ctx.fillRect(i * pitch, (hgt - barH) / 2, Math.max(1, pitch - 1), barH);
    }
    // playhead: solid ink line at current position
    if (dur) {
      ctx.fillStyle = color('--text', '#000');
      ctx.fillRect(Math.min(w - 2, progress * w), 0, 2, hgt);
    }
    time.textContent = `${fmtDuration(audio.currentTime)} / ${fmtDuration(dur)}`;
  }

  function seekFromEvent(ev) {
    const rect = canvas.getBoundingClientRect();
    const dur = audio.duration || duration || 0;
    if (dur) audio.currentTime = Math.min(1, Math.max(0, (ev.clientX - rect.left) / rect.width)) * dur;
    draw();
  }
  canvas.addEventListener('click', seekFromEvent);
  on(audio, 'timeupdate', draw);
  on(audio, 'loadedmetadata', draw);
  on(window, 'resize', draw);
  requestAnimationFrame(() => { attached = true; sync(); draw(); });
  return wrap;
}
