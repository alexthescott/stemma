// Audio player with a clickable waveform drawn on a canvas.
import { h, fmtDuration } from './dom.js';

export function waveformPlayer({ src, peaks, duration }) {
  const audio = h('audio', { controls: true, preload: 'metadata', src });
  const canvas = h('canvas', { class: 'waveform', height: 160, role: 'slider', 'aria-label': 'Seek' });
  const time = h('span', { class: 'time' }, '0:00');
  const wrap = h('div', { class: 'player' }, canvas, h('div', { class: 'player-row' }, time), audio);

  const style = getComputedStyle(document.documentElement);
  const color = (name, fallback) => style.getPropertyValue(name).trim() || fallback;

  function draw() {
    const dpr = window.devicePixelRatio || 1;
    const w = canvas.clientWidth || 600, hgt = 160;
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
  audio.addEventListener('timeupdate', draw);
  audio.addEventListener('loadedmetadata', draw);
  window.addEventListener('resize', draw);
  requestAnimationFrame(draw);
  return wrap;
}
