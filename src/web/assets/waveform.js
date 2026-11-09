// Audio player with a clickable waveform drawn on a canvas.
//
// The waveform shows a *window* of the file. By default the window is the whole file; zooming
// narrows it. The number of bars is however many fit across the canvas (one per BAR_PX), and each
// bar is the loudest of the peaks that fall inside its slice of the window, so detail follows
// the window rather than the length of the audio: a short hit fills the canvas with many thin
// bars, and zooming into a long track reveals finer peaks until the data runs out.
import { h, fmtDuration } from './dom.js';
import { audio, autoNextButton, stepButton } from './player.js';
import { maxZoom as zoomLimit, clampWindow, zoomWindow, visibleBars } from './wavemath.js';
const BAR_PX = 2; // CSS pixels per bar
const FOLLOW_AT = 0.35; // where the playhead sits while zoomed-in playback scrolls the waveform
const DRAG_PX = 4; // movement before a press counts as a pan instead of a click
// A 50% Bayer (ordered) dither tile in `color`, one CSS pixel per cell, so 1px bars read as a
// lighter tone of the ink rather than a different color.
const BAYER4 = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
function ditherPattern(ctx, color) {
    const tile = document.createElement('canvas');
    tile.width = tile.height = 4;
    const g = tile.getContext('2d');
    g.fillStyle = color;
    for (let y = 0; y < 4; y++)
        for (let x = 0; x < 4; x++)
            if (BAYER4[y][x] < 8)
                g.fillRect(x, y, 1, 1);
    return ctx.createPattern(tile, 'repeat');
}
// Drives the app-wide audio element (see player.js); it keeps playing after this view is gone.
//
// It can be created before its data exists (`peaks` null): it then has its final size from the first
// paint, shows `status` over a flat placeholder, and keeps its controls inert, so nothing on the page
// moves when the waveform arrives. Call `setData` (after the track is loaded) to bring it to life,
// or `setStatus` to say why there is nothing to show.
export function waveformPlayer({ key, peaks = null, duration = 0, status = '', loading = false }) {
    let ready = !!peaks;
    peaks = peaks || [];
    const ac = new AbortController();
    const on = (target, ev, fn, opts) => target.addEventListener(ev, fn, { signal: ac.signal, ...opts });
    let attached = false; // set after first paint; from then on a detached view unhooks itself
    const canvas = h('canvas', { class: 'waveform', role: 'slider', tabindex: 0,
        'aria-label': 'Seek (arrow keys skip 5 seconds, or a tenth of a short clip; + and - zoom, 0 shows all)' });
    const time = h('span', { class: 'time' }, '0:00');
    const totalDur = () => audio.duration || duration || 0;
    // Arrow keys skip 5 s, but never more than a tenth of a short clip.
    const stepFor = (secs) => Math.min(secs, Math.max(0.05, totalDur() * 0.1));
    const skip = (d) => { audio.currentTime = Math.max(0, Math.min(totalDur(), audio.currentTime + d)); draw(); };
    const play = h('button', { type: 'button', class: 'button primary round', 'aria-label': 'Play', onclick: () => { if (audio.paused)
            audio.play().catch(() => { });
        else
            audio.pause(); } }, '▶');
    const sync = () => {
        const playing = !audio.paused && !audio.ended;
        play.textContent = playing ? '❚❚' : '▶';
        play.setAttribute('aria-label', playing ? 'Pause' : 'Play');
    };
    for (const ev of ['play', 'pause', 'ended'])
        on(audio, ev, sync);
    // `timeupdate` only fires a few times a second, which makes the playhead move in steps. While
    // playing, redraw every frame so it glides; the loop stops by itself when playback does.
    let raf = 0;
    const tick = () => {
        raf = 0;
        draw();
        if (!audio.paused && !audio.ended && wrap.isConnected)
            raf = requestAnimationFrame(tick);
    };
    const kick = () => { if (!raf)
        raf = requestAnimationFrame(tick); };
    for (const ev of ['play', 'playing'])
        on(audio, ev, kick);
    // ---- the visible window, as fractions of the whole file ----
    let viewStart = 0, viewLen = 1;
    const barsAcross = () => Math.max(1, Math.floor((canvas.clientWidth || 600) / BAR_PX));
    // Zoom stops where there is about one peak per bar: further in, there is nothing more to show.
    const maxZoom = () => zoomLimit(peaks.length, barsAcross());
    const clampView = () => ({ start: viewStart, len: viewLen } = clampWindow(viewStart, viewLen, maxZoom()));
    // Zoom by `factor` keeping the point at `anchor` (a fraction of the file) under `ratio` (0..1 across the canvas).
    const zoomAt = (factor, anchor, ratio) => {
        ({ start: viewStart, len: viewLen } = zoomWindow({ start: viewStart, len: viewLen }, factor, anchor, ratio, maxZoom()));
        draw();
    };
    const playheadFrac = () => (totalDur() ? audio.currentTime / totalDur() : 0);
    // Buttons and keys zoom around the playhead if it is on screen, else the middle of the view.
    const zoomCentered = (factor) => {
        const p = playheadFrac();
        const inView = p >= viewStart && p <= viewStart + viewLen;
        const anchor = inView ? p : viewStart + viewLen / 2;
        zoomAt(factor, anchor, (anchor - viewStart) / viewLen);
    };
    const fit = () => { viewStart = 0; viewLen = 1; draw(); };
    const zoomIn = h('button', { type: 'button', class: 'button skip', 'aria-label': 'Zoom in', onclick: () => zoomCentered(2) }, '+');
    const zoomOut = h('button', { type: 'button', class: 'button skip', 'aria-label': 'Zoom out', onclick: () => zoomCentered(0.5) }, '−');
    const zoomFit = h('button', { type: 'button', class: 'button skip', 'aria-label': 'Show the whole file', onclick: fit }, 'fit');
    const zoomBox = h('div', { class: 'zoom' }, zoomOut, zoomIn, zoomFit);
    const controls = h('div', { class: 'player-controls', inert: !ready }, stepButton(-1, ac.signal), h('button', { type: 'button', class: 'button skip', 'aria-label': 'Back 10 seconds', onclick: () => skip(-10) }, '−10'), play, h('button', { type: 'button', class: 'button skip', 'aria-label': 'Forward 10 seconds', onclick: () => skip(10) }, '+10'), stepButton(1, ac.signal), zoomBox, autoNextButton(ac.signal), time);
    const wrap = h('div', { class: 'player', 'data-key': key }, canvas, controls);
    canvas.addEventListener('keydown', (ev) => {
        if (!ready)
            return;
        if (ev.key === 'ArrowLeft') {
            skip(-stepFor(5));
            ev.preventDefault();
        }
        else if (ev.key === 'ArrowRight') {
            skip(stepFor(5));
            ev.preventDefault();
        }
        else if (ev.key === ' ') {
            play.click();
            ev.preventDefault();
        }
        else if (ev.key === '+' || ev.key === '=') {
            zoomCentered(2);
            ev.preventDefault();
        }
        else if (ev.key === '-' || ev.key === '_') {
            zoomCentered(0.5);
            ev.preventDefault();
        }
        else if (ev.key === '0') {
            fit();
            ev.preventDefault();
        }
    });
    const style = getComputedStyle(document.documentElement);
    const color = (name, fallback) => style.getPropertyValue(name).trim() || fallback;
    // The unplayed part is drawn as a 50% ordered dither of the ink, like the rest of the UI.
    let dither = null; // { color, pattern }
    const ditherFill = (ctx, ink) => {
        if (!dither || dither.color !== ink || dither.ctx !== ctx) {
            dither = { color: ink, ctx, pattern: ditherPattern(ctx, ink) };
        }
        return dither.pattern;
    };
    // Short clips read better with hundredths of a second than as 0:00 / 0:01.
    const fmtTime = (t, dur) => (dur < 10 ? `${t.toFixed(2)}s` : fmtDuration(t));
    let dragging = false;
    function draw() {
        if (attached && !wrap.isConnected) {
            ac.abort();
            return;
        }
        const dpr = window.devicePixelRatio || 1;
        const w = canvas.clientWidth || 600, hgt = canvas.clientHeight || 160;
        // Assigning width/height reallocates the bitmap, so only do it when the size really changed.
        if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(hgt * dpr)) {
            canvas.width = w * dpr;
            canvas.height = hgt * dpr;
        }
        const ctx = canvas.getContext('2d');
        ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
        ctx.clearRect(0, 0, w, hgt);
        if (!ready) {
            drawPlaceholder(ctx, w, hgt);
            time.textContent = '\u2013';
            return;
        }
        const dur = totalDur();
        const progress = playheadFrac();
        for (const b of [zoomIn, zoomOut, zoomFit])
            b.disabled = maxZoom() < 2;
        clampView();
        // While playing zoomed in, the waveform scrolls under the playhead: it moves freely until it
        // reaches FOLLOW_AT across the view, then stays there while the waveform passes beneath it.
        // (A seek to somewhere off screen puts it back at that spot.) The window moves in whole bars,
        // so the bars themselves don't change shape as they scroll.
        if (viewLen < 1 && !audio.paused && !dragging && (progress > viewStart + viewLen * FOLLOW_AT || progress < viewStart)) {
            const nb = Math.max(1, Math.min(barsAcross(), Math.ceil(viewLen * peaks.length)));
            const step = viewLen / nb;
            viewStart = Math.round((progress - viewLen * FOLLOW_AT) / step) * step;
            clampView();
        }
        // One bar per BAR_PX of canvas, each the loudest peak in its slice of the window.
        const levels = visibleBars(peaks, viewStart, viewLen, barsAcross());
        const bars = levels.length;
        const pitch = w / bars;
        const played = color('--accent', '#ff4a1c');
        ctx.imageSmoothingEnabled = false;
        const unplayed = ditherFill(ctx, color('--wave', '#0d0d0d'));
        const trackH = viewLen < 1 ? 5 : 0; // room for the position strip when zoomed
        const usable = hgt - trackH;
        const drawBars = (fill) => {
            ctx.fillStyle = fill;
            for (let i = 0; i < bars; i++) {
                const barH = Math.max(2, levels[i] * usable);
                ctx.fillRect(i * pitch, (usable - barH) / 2, Math.max(1, pitch - 1), barH);
            }
        };
        drawBars(unplayed);
        // The played part is cut exactly at the playhead, not at the nearest bar.
        const playX = Math.max(0, Math.min(w, ((progress - viewStart) / viewLen) * w));
        if (playX > 0) {
            ctx.save();
            ctx.beginPath();
            ctx.rect(0, 0, playX, hgt);
            ctx.clip();
            ctx.clearRect(0, 0, playX, hgt); // don't let the unplayed dither show through at bar edges
            drawBars(played);
            ctx.restore();
        }
        // Playhead: a solid ink line, while it is inside the window.
        if (dur && progress >= viewStart && progress <= viewStart + viewLen) {
            ctx.fillStyle = color('--text', '#000');
            ctx.fillRect(Math.min(w - 2, playX), 0, 2, usable);
        }
        // When zoomed, a thin strip shows which part of the whole file this is.
        if (trackH) {
            ctx.fillStyle = unplayed;
            ctx.globalAlpha = 0.35;
            ctx.fillRect(0, hgt - 3, w, 3);
            ctx.globalAlpha = 1;
            ctx.fillStyle = color('--text', '#000');
            ctx.fillRect(viewStart * w, hgt - 3, Math.max(4, viewLen * w), 3);
        }
        drawStatus(ctx, w, hgt);
        time.textContent = `${fmtTime(audio.currentTime, dur)} / ${fmtTime(dur, dur)}`;
    }
    // A flat, faint line with the status over it: the same size as the real thing. While the waveform
    // is on its way, a soft swell of bars travels along it so the wait reads as work in progress, not
    // a dead player (a still, uneven shape instead under reduced motion).
    let loading_ = loading;
    let loadRaf = 0;
    const still = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
    function drawPlaceholder(ctx, w, hgt) {
        ctx.fillStyle = color('--wave', '#9a9a9a');
        const n = barsAcross(), pitch = w / n;
        const t = still ? 0 : performance.now() / 700;
        for (let i = 0; i < n; i++) {
            // Two slow waves of different length, so the swell never repeats exactly.
            const swell = loading_ ? (Math.sin(i / 9 - t) + Math.sin(i / 23 - t * 0.6) + 2) / 4 : 0;
            const bar = 4 + swell * Math.min(hgt * 0.4, 60);
            ctx.globalAlpha = loading_ ? 0.25 + swell * 0.35 : 0.35;
            ctx.fillRect(i * pitch, (hgt - bar) / 2, Math.max(1, pitch - 1), bar);
        }
        ctx.globalAlpha = 1;
        drawStatus(ctx, w, hgt);
    }
    const loadTick = () => {
        loadRaf = 0;
        if (!loading_ || ready || !wrap.isConnected)
            return;
        draw();
        loadRaf = requestAnimationFrame(loadTick);
    };
    const startLoading = () => { if (loading_ && !ready && !still && !loadRaf)
        loadRaf = requestAnimationFrame(loadTick); };
    function drawStatus(ctx, w, hgt) {
        if (!currentStatus)
            return;
        ctx.fillStyle = color('--muted', '#666');
        ctx.font = `600 14px ${getComputedStyle(canvas).fontFamily}`;
        ctx.textAlign = 'center';
        ctx.textBaseline = 'middle';
        ctx.fillText(currentStatus, w / 2, hgt / 2 - 18);
    }
    let currentStatus = status;
    wrap.setStatus = (text) => { currentStatus = text; loading_ = false; draw(); };
    wrap.setLoading = (on) => { loading_ = on; if (on)
        startLoading();
    else
        draw(); };
    wrap.setData = ({ peaks: p, duration: d }) => {
        peaks = p;
        duration = d;
        ready = true;
        loading_ = false;
        currentStatus = '';
        viewStart = 0;
        viewLen = 1;
        controls.removeAttribute('inert');
        draw();
    };
    const xRatio = (ev) => {
        const rect = canvas.getBoundingClientRect();
        return Math.min(1, Math.max(0, (ev.clientX - rect.left) / rect.width));
    };
    function seekFromEvent(ev) {
        const dur = totalDur();
        if (dur)
            audio.currentTime = (viewStart + xRatio(ev) * viewLen) * dur;
        draw();
    }
    // Press and release seeks; press, drag and release pans (when zoomed in).
    let press = null;
    on(canvas, 'pointerdown', (ev) => {
        if (!ready)
            return;
        press = { x: ev.clientX, start: viewStart, moved: false };
        canvas.setPointerCapture?.(ev.pointerId);
    });
    on(canvas, 'pointermove', (ev) => {
        if (!press)
            return;
        const dx = ev.clientX - press.x;
        if (!press.moved && Math.abs(dx) < DRAG_PX)
            return;
        if (viewLen >= 1)
            return; // nothing to pan
        press.moved = true;
        dragging = true;
        viewStart = press.start - (dx / (canvas.clientWidth || 600)) * viewLen;
        clampView();
        draw();
    });
    const release = (ev, cancelled) => {
        if (!press)
            return;
        const wasClick = !press.moved && !cancelled;
        press = null;
        dragging = false;
        if (wasClick)
            seekFromEvent(ev);
    };
    on(canvas, 'pointerup', (ev) => release(ev, false));
    on(canvas, 'pointercancel', (ev) => release(ev, true));
    // Pinch or Ctrl/Cmd + scroll zooms around the pointer; sideways scrolling pans.
    on(canvas, 'wheel', (ev) => {
        if (!ready || maxZoom() < 2)
            return;
        if (ev.ctrlKey || ev.metaKey) {
            ev.preventDefault();
            const r = xRatio(ev);
            zoomAt(Math.exp(-ev.deltaY * 0.01), viewStart + r * viewLen, r);
        }
        else if (viewLen < 1 && Math.abs(ev.deltaX) > Math.abs(ev.deltaY)) {
            ev.preventDefault();
            viewStart += (ev.deltaX / (canvas.clientWidth || 600)) * viewLen;
            clampView();
            draw();
        }
    }, { passive: false });
    on(audio, 'timeupdate', draw);
    on(audio, 'loadedmetadata', draw);
    on(window, 'resize', draw);
    on(window, 'stemma-theme', draw); // repaint in the new ink and highlight (see prefs.js)
    requestAnimationFrame(() => { attached = true; sync(); draw(); if (!audio.paused)
        kick(); startLoading(); });
    return wrap;
}
