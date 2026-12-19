// A song plays without its waveform; the player and the waveform view.
import { check, mod } from './harness.mjs';

export async function playback(ctx) {
  const { page, A } = ctx;
  // A song plays without waiting for its waveform: hold every waveform request open and open one.
  await page.eval(`(() => { const real = window.fetch; window.__realFetch = real; window.fetch = (u, o) => String(u?.url ?? u).includes('kind=waveform') ? new Promise(() => {}) : real(u, o); const d = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'src'); Object.defineProperty(HTMLMediaElement.prototype, 'src', { ...d, set(v) { window.__audioSrc = v; d.set.call(this, v); } }); })()`);
  await page.go(`#/p/${encodeURIComponent('Night Drive')}?path=song.wav`);
  await page.waitFor("String(window.__audioSrc || '').includes('song.wav')", 'the song to be loaded while its waveform is still pending');
  check(true, 'a song is loaded into the player without waiting for its waveform');
  // iOS only lets the lock screen scrub a media element that is in the document.
  check(await page.eval("String(document.querySelector('body > audio')?.src || '').includes('song.wav')"), 'the player\'s audio element is in the document (the lock screen can scrub it)');
  // A paused track whose element has gone bad (iOS drops a paused stream) must resume, not stay
  // stuck until the app is relaunched: play reloads the same file and goes back to where it was.
  const resumed = await page.eval(`${mod('player.js')}.then(async (p) => {
    const a = p.audio;
    const within = (ms, pr) => Promise.race([pr, new Promise((r) => setTimeout(r, ms))]);
    // A real, decodable file (the seeded song.wav is random bytes): 3 s of 8 kHz 8-bit silence.
    const n = 24000, b = new DataView(new ArrayBuffer(44 + n)); let o = 0;
    const s4 = (t) => { for (const c of t) b.setUint8(o++, c.charCodeAt(0)); };
    const u32 = (v) => { b.setUint32(o, v, true); o += 4; }; const u16 = (v) => { b.setUint16(o, v, true); o += 2; };
    s4('RIFF'); u32(36 + n); s4('WAVE'); s4('fmt '); u32(16); u16(1); u16(1); u32(8000); u32(8000); u16(1); u16(8); s4('data'); u32(n);
    for (let i = 0; i < n; i++) b.setUint8(44 + i, 128);
    const src = URL.createObjectURL(new Blob([b.buffer], { type: 'audio/wav' }));
    const meta = () => within(5000, new Promise((r) => { if (a.readyState >= 1) r(); else a.addEventListener('loadedmetadata', r, { once: true }); }));
    p.loadTrack({ key: 'ui-resume', title: 'silence.wav', src });
    await meta();
    a.currentTime = 1.5; a.dispatchEvent(new Event('timeupdate'));
    window.__audioSrc = '';
    a.dispatchEvent(new Event('error')); // paused, mid-track: the connection went, not the file
    const stayed = p.getTrack()?.key === 'ui-resume' && window.__audioSrc === '';
    const real = a.play;
    a.play = function () { a.play = real; return Promise.reject(new DOMException('gone', 'NotSupportedError')); };
    p.resume();
    await new Promise((r) => setTimeout(r, 50));
    const reloaded = window.__audioSrc === src;
    await meta();
    await new Promise((r) => setTimeout(r, 100));
    a.pause();
    const at = a.currentTime;
    p.clearTrack();
    return { stayed, reloaded, at };
  })`);
  check(resumed.stayed, 'an error while paused mid-track keeps the track (no skip, no reload yet)');
  check(resumed.reloaded && Math.abs(resumed.at - 1.5) < 0.2, `play after the element went bad reloads the track at the same place (at ${resumed.at})`);
  // A play counts once after half of a short track is actually heard; seeking about adds nothing.
  const HASH = 'ab'.repeat(32);
  const listens = await page.eval(`${mod('player.js')}.then(async (p) => {
    const a = p.audio;
    const n = 24000, b = new DataView(new ArrayBuffer(44 + n)); let o = 0;
    const s4 = (t) => { for (const c of t) b.setUint8(o++, c.charCodeAt(0)); };
    const u32 = (v) => { b.setUint32(o, v, true); o += 4; }; const u16 = (v) => { b.setUint16(o, v, true); o += 2; };
    s4('RIFF'); u32(36 + n); s4('WAVE'); s4('fmt '); u32(16); u16(1); u16(1); u32(8000); u32(8000); u16(1); u16(8); s4('data'); u32(n);
    for (let i = 0; i < n; i++) b.setUint8(44 + i, 128);
    const src = URL.createObjectURL(new Blob([b.buffer], { type: 'audio/wav' }));
    const count = async () => (await (await fetch('/api/projects/Night%20Drive/filemeta')).json()).listens['${HASH}'] || 0;
    p.loadTrack({ key: 'ui-listen', title: 'listen.wav', src, listen: { project: 'Night Drive', hash: '${HASH}' } });
    await new Promise((r) => { if (a.readyState >= 1) r(); else a.addEventListener('loadedmetadata', r, { once: true }); });
    a.currentTime = 2.5; await new Promise((r) => setTimeout(r, 300)); // a seek is not listening
    const afterSeek = await count();
    a.currentTime = 0;
    await a.play();
    await new Promise((r) => setTimeout(r, 2500));
    a.pause();
    const first = await count();
    a.currentTime = 0; await a.play(); await new Promise((r) => setTimeout(r, 2000)); a.pause();
    const again = await count();
    p.clearTrack();
    return { afterSeek, first, again };
  })`, { gesture: true });
  check(listens.afterSeek === 0, 'seeking a track does not count as a play');
  check(listens.first === 1, `playing past half of a short track counts one play (got ${listens.first})`);
  check(listens.again === 1, `playing it again in the same page session counts nothing more (got ${listens.again})`);
  // The waveform view itself: it paints, a click seeks, the keys skip and zoom, a wheel zooms and a
  // drag pans a zoomed view without seeking.
  const wave = await page.eval(`Promise.all([${mod('waveform.js')}, ${mod('player.js')}]).then(async ([w, p]) => {
    const n = 24000, b = new DataView(new ArrayBuffer(44 + n)); let o = 0;
    const s4 = (t) => { for (const c of t) b.setUint8(o++, c.charCodeAt(0)); };
    const u32 = (v) => { b.setUint32(o, v, true); o += 4; }; const u16 = (v) => { b.setUint16(o, v, true); o += 2; };
    s4('RIFF'); u32(36 + n); s4('WAVE'); s4('fmt '); u32(16); u16(1); u16(1); u32(8000); u32(8000); u16(1); u16(8); s4('data'); u32(n);
    for (let i = 0; i < n; i++) b.setUint8(44 + i, 128);
    const src = URL.createObjectURL(new Blob([b.buffer], { type: 'audio/wav' }));
    p.loadTrack({ key: 'ui-wave', title: 'wave.wav', src });
    // Never wait without a limit: a load that stalls fails the checks below instead of hanging the run.
    await Promise.race([new Promise((r) => { if (p.audio.readyState >= 1) r(); else p.audio.addEventListener('loadedmetadata', r, { once: true }); }),
      new Promise((r) => setTimeout(r, 5000))]);
    const host = document.createElement('div'); host.style.cssText = 'position:fixed;left:0;top:0;width:600px;z-index:99999';
    document.body.append(host);
    const peaks = Array.from({ length: 600 }, (_, i) => 0.2 + 0.8 * Math.abs(Math.sin(i / 7)));
    const view = w.waveformPlayer({ key: 'ui-wave', peaks, duration: 3 });
    host.append(view);
    const canvas = view.querySelector('canvas');
    canvas.setPointerCapture = () => {};
    const frame = () => canvas.toDataURL();
    const painted = () => { const d = canvas.getContext('2d').getImageData(0, 0, canvas.width, canvas.height).data; let n = 0; for (let i = 3; i < d.length; i += 4) if (d[i]) n++; return n; };
    // It paints on an animation frame: wait for the first bars, but never without a limit.
    for (let t = 0; t < 40 && !painted(); t++) await new Promise((r) => setTimeout(r, 50));
    const rect = canvas.getBoundingClientRect();
    const at = (f) => rect.left + rect.width * f;
    const pointer = (type, x) => canvas.dispatchEvent(new PointerEvent(type, { clientX: x, clientY: rect.top + 10, pointerId: 1, bubbles: true }));
    const key = (k) => canvas.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true }));
    const tick = () => new Promise((r) => setTimeout(r, 30));
    const out = { painted: painted() };
    pointer('pointerdown', at(0.25)); pointer('pointerup', at(0.25)); await tick();
    out.sought = p.audio.currentTime;
    key('ArrowRight'); await tick();
    out.skipped = p.audio.currentTime - out.sought;
    const whole = frame();
    key('+'); await tick(); key('+'); await tick();
    const zoomed = frame();
    out.zoomChanges = zoomed !== whole;
    const before = p.audio.currentTime;
    pointer('pointerdown', at(0.5)); pointer('pointermove', at(0.2)); pointer('pointerup', at(0.2)); await tick();
    out.dragPans = frame() !== zoomed && p.audio.currentTime === before;
    key('0'); await tick();
    out.fitBack = frame() === whole;
    canvas.dispatchEvent(new WheelEvent('wheel', { ctrlKey: true, deltaY: -100, clientX: at(0.5), clientY: rect.top + 10, bubbles: true, cancelable: true })); await tick();
    out.wheelZooms = frame() !== whole;
    key('0'); await tick();
    view.setStatus('nothing here'); await tick();
    out.status = frame() !== whole;
    host.remove(); p.clearTrack();
    return out;
  })`);
  check(wave.painted > 500, `the waveform paints bars (${wave.painted} pixels)`);
  check(Math.abs(wave.sought - 0.75) < 0.1, `a click on the waveform seeks to that point (${wave.sought})`);
  check(Math.abs(wave.skipped - 0.3) < 0.05, `the right arrow skips a tenth of a short clip (${wave.skipped})`);
  check(wave.zoomChanges && wave.fitBack, 'the + key zooms and the 0 key shows the whole file again');
  check(wave.dragPans, 'dragging a zoomed waveform pans it without seeking');
  check(wave.wheelZooms, 'ctrl + wheel zooms the waveform');
  check(wave.status, 'a status line is drawn over the waveform');
  // While the waveform is pending the placeholder moves (a swell travels along it); it is still when it is not.
  // A late animation frame can leave two samples equal, so look for a change for a few seconds.
  const moved = await page.eval(`new Promise((resolve) => {
    const c = document.querySelector('canvas.waveform'); const first = c.toDataURL(); const t0 = performance.now();
    const look = () => (c.toDataURL() !== first ? resolve(true) : performance.now() - t0 > 3000 ? resolve(false) : setTimeout(look, 100));
    look();
  })`);
  check(moved, 'the waveform placeholder animates while the waveform is being made');
}
