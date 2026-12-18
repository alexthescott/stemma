import { h, fmtDuration } from './dom.js';
import { visibleBars } from './wavemath.js';
import { audio, autoNextButton, clearTrack, getQueue, getTrack, onChange, playKey, resume, stepButton } from './player.js';
import { clearPlate, paintPlate, waveformPlate } from './trackart.js';
const PLAY = '▶︎'; // ︎: the text glyph, not iOS's colour emoji
let dockRefresh = () => { };
/** Call after the page content changes. */
export const refreshDock = () => dockRefresh();
// Colours are read once per theme/highlight change, not per frame.
let themeEpoch = 0;
new MutationObserver(() => { themeEpoch++; })
    .observe(document.documentElement, { attributes: true, attributeFilter: ['class', 'data-theme', 'style'] });
/** The played part in the highlight. Returns draw(fraction). */
function waveDrawer(canvas, bar) {
    let wc = null; // cached layout: only changes with the track, the canvas width or the theme
    let colors = null;
    let epoch = -1;
    return (frac) => {
        const peaks = getTrack()?.peaks;
        canvas.hidden = !peaks;
        bar.classList.toggle('has-wave', !!peaks);
        if (!peaks) {
            wc = null;
            return;
        }
        if (epoch !== themeEpoch) {
            epoch = themeEpoch;
            colors = null;
            wc = null;
        }
        const dpr = window.devicePixelRatio || 1;
        const cw = canvas.clientWidth;
        if (!wc || wc.peaks !== peaks || wc.cw !== cw || wc.dpr !== dpr) {
            const w = Math.max(1, Math.round(cw * dpr)), ht = Math.max(1, Math.round(canvas.clientHeight * dpr));
            if (canvas.width !== w || canvas.height !== ht) {
                canvas.width = w;
                canvas.height = ht;
            }
            const step = Math.max(2, Math.round(3 * dpr));
            const bars = visibleBars(peaks, 0, 1, Math.floor(w / step));
            wc = { peaks, cw, dpr, w, ht, bars, bw: w / bars.length, played: -1 };
        }
        const playedBars = Math.floor(frac * wc.bars.length + 0.5);
        if (playedBars === wc.played)
            return;
        wc.played = playedBars;
        if (!colors) {
            const css = getComputedStyle(document.documentElement);
            colors = { ink: css.getPropertyValue('--ink').trim() || '#000', sig: css.getPropertyValue('--sig').trim() || '#f40' };
        }
        const { w, ht, bars, bw } = wc;
        const g = canvas.getContext('2d');
        g.clearRect(0, 0, w, ht);
        for (const [fill, from, to] of [[colors.sig, 0, playedBars], [colors.ink, playedBars, bars.length]]) {
            g.fillStyle = fill;
            for (let i = from; i < to; i++) {
                const bh = Math.max(1, bars[i] * ht);
                g.fillRect(i * bw, (ht - bh) / 2, Math.max(1, bw - dpr), bh);
            }
        }
    };
}
/** Makes `bar` a seek slider: tap or drag (pointer capture, for touch scrubbing), arrow keys. */
function seekable(bar) {
    const seekTo = (ev) => {
        const r = bar.getBoundingClientRect();
        if (audio.duration)
            audio.currentTime = Math.min(1, Math.max(0, (ev.clientX - r.left) / r.width)) * audio.duration;
    };
    bar.tabIndex = 0;
    bar.setAttribute('role', 'slider');
    bar.setAttribute('aria-label', 'Seek');
    bar.addEventListener('pointerdown', (ev) => { bar.setPointerCapture(ev.pointerId); seekTo(ev); });
    bar.addEventListener('pointermove', (ev) => { if (bar.hasPointerCapture(ev.pointerId))
        seekTo(ev); });
    bar.addEventListener('keydown', (ev) => {
        const d = ev.key === 'ArrowRight' ? 5 : ev.key === 'ArrowLeft' ? -5 : 0;
        if (!d)
            return;
        ev.preventDefault();
        nudge(d);
    });
}
const isPlaying = () => !audio.paused && !audio.ended;
const togglePlay = () => { if (audio.paused)
    resume();
else
    audio.pause(); };
const nudge = (d) => { audio.currentTime = Math.max(0, Math.min(audio.duration || 0, audio.currentTime + d)); };
/** The page-wide player keys, as on YouTube: space or k plays and pauses, j and l go back and
 *  forward 10 seconds. Only while a track is loaded, never while typing, and never over a key
 *  something on the page already handled (the waveform, the file desktop's type-to-find). */
export function playerKey(ev) {
    if (ev.defaultPrevented || ev.metaKey || ev.ctrlKey || ev.altKey || !getTrack())
        return false;
    const t = ev.target;
    if (t?.closest?.('input, textarea, select, [contenteditable]:not([contenteditable="false"])'))
        return false;
    const k = ev.key.length === 1 ? ev.key.toLowerCase() : ev.key;
    // Space on a focused button or link presses it; that is its job, not the player's.
    if (k === ' ' && t?.closest?.('button, a[href], summary, [role="button"], [role="menuitem"]'))
        return false;
    if (k === ' ' || k === 'k') {
        if (!ev.repeat)
            togglePlay();
    } // a held key toggles once, not on every repeat
    else if (k === 'j')
        nudge(-10);
    else if (k === 'l')
        nudge(10);
    else
        return false;
    ev.preventDefault();
    return true;
}
const trackTitle = (t) => t.tagTitle || t.title || '';
const artSrc = (t) => t?.artwork?.[0]?.src || '';
const byline = (t) => [t.artist, t.album].filter(Boolean).join(' · ');
// The cover, else a picture made here (trackart.ts): never a blank square.
const setArt = (el, t) => {
    const src = artSrc(t);
    const id = src || `plate:${t.key}:${t.peaks ? t.peaks.length : 0}:${themeEpoch}`;
    if (el.dataset.src === id)
        return;
    el.dataset.src = id;
    clearPlate(el);
    if (src) {
        el.replaceChildren(h('img', { src, alt: '', draggable: 'false' }));
        return;
    }
    if (t.peaks?.length) {
        const canvas = waveformPlate(t.peaks);
        canvas.classList.add('plate-wave');
        el.replaceChildren(canvas);
    }
    else {
        el.replaceChildren();
        paintPlate(el, t.key);
    }
};
const setWidth = (fill, frac, duration) => { fill.style.width = duration ? `${frac * 100}%` : '0'; };
function createMiniPlayer() {
    const art = h('div', { class: 'dock-art', 'aria-hidden': 'true' });
    const title = h('div', { class: 'dock-title' });
    const sub = h('div', { class: 'dock-sub muted' });
    const wave = h('canvas', { class: 'dock-wave', 'aria-hidden': 'true' });
    const fill = h('div', { class: 'dock-fill' });
    const bar = h('div', { class: 'dock-bar' }, wave, fill);
    seekable(bar);
    const play = h('button', { type: 'button', class: 'button primary round', onclick: togglePlay }, PLAY);
    const open = h('button', { type: 'button', class: 'dock-open', 'aria-label': 'Open the player' }, art);
    const link = h('a', { class: 'dock-link', title: 'show this file in the project' }, title);
    const info = h('div', { class: 'dock-info' }, open, h('div', { class: 'dock-text' }, link, sub));
    const el = h('div', { class: 'dock', hidden: true, role: 'region', 'aria-label': 'Now playing' }, info, play, stepButton(1, undefined, 'button small dock-next'), bar);
    const drawWave = waveDrawer(wave, bar);
    return {
        el, bar, play, open,
        showTrack(t) {
            title.textContent = trackTitle(t);
            if (t.href)
                link.setAttribute('href', t.href);
            else
                link.removeAttribute('href');
            sub.textContent = byline(t);
            sub.hidden = !sub.textContent;
            setArt(art, t);
        },
        showTime(frac, duration) { drawWave(frac); setWidth(fill, frac, duration); },
    };
}
function createSheet(onOpened) {
    const art = h('div', { class: 'sheet-art', 'aria-hidden': 'true' });
    const link = h('a', { class: 'sheet-link', title: 'show this file in the project', onclick: () => close() });
    const title = h('h2', { class: 'sheet-title' }, link);
    const sub = h('div', { class: 'muted sheet-sub' });
    const wave = h('canvas', { class: 'sheet-wave', 'aria-hidden': 'true' });
    const fill = h('div', { class: 'dock-fill' });
    const bar = h('div', { class: 'sheet-bar' }, wave, fill);
    seekable(bar);
    const drawWave = waveDrawer(wave, bar);
    const elapsed = h('span', null, '0:00');
    const remaining = h('span', null, '0:00');
    const play = h('button', { type: 'button', class: 'button primary round big', onclick: togglePlay }, PLAY);
    const queueList = h('ol', { class: 'queue-list' });
    const queueHead = h('h3', { class: 'queue-head' }, 'queue');
    let root = null;
    let abort = null; // unhooks the sheet's buttons from the player when it closes
    let lastFocus = null;
    function close() {
        if (!root)
            return;
        root.remove();
        root = null;
        abort?.abort();
        document.body.classList.remove('sheet-open');
        document.removeEventListener('keydown', onKey);
        lastFocus?.focus?.();
    }
    const onKey = (ev) => { if (ev.key === 'Escape')
        close(); };
    function open() {
        if (root || !getTrack())
            return;
        lastFocus = document.activeElement;
        abort = new AbortController();
        const { signal } = abort;
        const closeBtn = h('button', { type: 'button', class: 'button small', 'aria-label': 'Close the player', onclick: close }, '⌄ close');
        const stop = h('button', { type: 'button', class: 'button small', onclick: () => { close(); clearTrack(); } }, 'stop');
        const skip = (d) => () => nudge(d);
        root = h('div', { class: 'sheet', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Now playing' }, h('div', { class: 'sheet-top' }, closeBtn, h('span', { class: 'muted' }, 'now playing'), stop), h('div', { class: 'sheet-scroll' }, art, title, sub, bar, h('div', { class: 'sheet-times' }, elapsed, remaining), h('div', { class: 'sheet-controls' }, stepButton(-1, signal, 'button skip'), h('button', { type: 'button', class: 'button', 'aria-label': 'Back 10 seconds', onclick: skip(-10) }, '−10'), play, h('button', { type: 'button', class: 'button', 'aria-label': 'Forward 10 seconds', onclick: skip(10) }, '+10'), stepButton(1, signal, 'button skip')), h('div', { class: 'sheet-opts' }, autoNextButton(signal)), queueHead, queueList));
        document.body.append(root);
        document.body.classList.add('sheet-open');
        document.addEventListener('keydown', onKey);
        onOpened();
        closeBtn.focus();
    }
    function drawQueue(current) {
        const q = getQueue();
        queueHead.hidden = queueList.hidden = q.length < 2;
        queueList.replaceChildren(...q.map((it) => {
            const cur = it.key === current.key;
            const name = it.info?.tagTitle || it.title;
            const by = it.info?.artist || '';
            return h('li', { class: cur ? 'current' : '' }, h('button', { type: 'button', class: 'queue-item', 'aria-current': cur ? 'true' : null, onclick: () => { playKey(it.key); } }, h('span', { class: 'queue-mark', 'aria-hidden': 'true' }, cur ? (isPlaying() ? '▶︎' : '❚❚') : ''), h('span', { class: 'queue-name' }, name, by && h('span', { class: 'muted' }, ` · ${by}`))));
        }));
        queueList.querySelector('.current')?.scrollIntoView?.({ block: 'nearest' });
    }
    return {
        bar, play, open, close,
        get isOpen() { return !!root; },
        showTrack(t) {
            link.textContent = trackTitle(t);
            if (t.href)
                link.setAttribute('href', t.href);
            else
                link.removeAttribute('href');
            sub.textContent = byline(t);
            setArt(art, t);
            drawQueue(t);
        },
        showTime(frac, duration) {
            drawWave(frac);
            setWidth(fill, frac, duration);
            elapsed.textContent = fmtDuration(audio.currentTime);
            remaining.textContent = duration ? `-${fmtDuration(Math.max(0, duration - audio.currentTime))}` : '';
        },
    };
}
export function mountDock() {
    // In the document, outside #app (which pages replace): iOS only lets the lock screen scrub an
    // element that is in a page. Detached, it showed the track but with a bar you couldn't grab.
    // With no `controls` attribute it takes no space.
    if (!audio.isConnected)
        document.body.append(audio);
    const mini = createMiniPlayer();
    const sheet = createSheet(() => paintAll());
    mini.open.addEventListener('click', sheet.open);
    const paintTime = () => {
        const d = audio.duration || 0;
        const frac = d ? audio.currentTime / d : 0;
        mini.showTime(frac, d);
        for (const b of [mini.bar, sheet.bar]) {
            b.setAttribute('aria-valuenow', String(Math.round(audio.currentTime)));
            b.setAttribute('aria-valuemax', String(Math.round(d)));
        }
        if (sheet.isOpen)
            sheet.showTime(frac, d);
    };
    const paintAll = () => {
        const track = getTrack();
        const shown = !!track;
        mini.el.hidden = !shown;
        document.body.classList.toggle('has-dock', shown);
        if (!track && sheet.isOpen)
            sheet.close();
        if (track)
            mini.showTrack(track);
        const playing = isPlaying();
        for (const b of [mini.play, sheet.play]) {
            b.textContent = playing ? '❚❚' : PLAY;
            b.setAttribute('aria-label', playing ? 'Pause' : 'Play');
        }
        if (sheet.isOpen && track)
            sheet.showTrack(track);
        paintTime();
    };
    document.body.append(mini.el);
    // Page content pads by whatever height the dock measures.
    const syncHeight = () => document.body.style.setProperty('--dock-h', `${mini.el.offsetHeight}px`);
    new ResizeObserver(syncHeight).observe(mini.el);
    for (const ev of ['play', 'pause', 'ended'])
        audio.addEventListener(ev, paintAll);
    for (const ev of ['timeupdate', 'loadedmetadata', 'durationchange'])
        audio.addEventListener(ev, paintTime);
    onChange(paintAll);
    document.addEventListener('keydown', playerKey);
    dockRefresh = paintAll;
    paintAll();
}
