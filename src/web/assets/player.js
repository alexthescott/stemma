// One audio element for the whole app, living outside the page content so it keeps playing
// while you move between folders, files and projects. Pages attach views to it (the waveform
// player in the file viewer); a docked bar shows it whenever the current page is not.
import { h, fmtDuration } from './dom.js';
import { visibleBars } from './wavemath.js';
import { uiPref, saveUiPref } from './prefs.js';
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
    lastGood = 0;
    audio.src = t.src;
    if (wasPlaying || play)
        audio.play().catch(() => { });
    syncMediaSession();
    emit();
}
// ---- the queue: the audio files of the folder being viewed, in album order ----
const TAG_FETCH_LIMIT = 100; // a folder of hundreds of samples is not an album: name order, no tag lookups
const RESTART_AFTER = 3; // "previous" restarts the track when it is further in than this many seconds
let queue = []; // [{ key, path, title, href, load }] in play order
let queueId = '';
let queueSeq = 0;
export const getAutoNext = () => uiPref('autoNext', 'on', ['on', 'off']) !== 'off';
export function setAutoNext(on) {
    saveUiPref('autoNext', on ? 'on' : 'off');
    emit();
}
/** The queue in play order: [{ key, title, href, info }], `info` being the file's tags when known. */
export const getQueue = () => queue.map((q) => ({ key: q.key, title: q.title, href: q.href, info: knownInfo.get(q.key) || null }));
/** Play the queue item with `key` (a tap in the queue list). Returns false if it can't be played. */
export async function playKey(key) {
    const to = queue.find((q) => q.key === key);
    if (!to || (track && track.key === key))
        return !!to;
    const from = track?.key;
    const onPage = [...document.querySelectorAll('.player[data-key]')].some((p) => p.dataset.key === from);
    let loaded = null;
    try {
        loaded = await to.load();
    }
    catch {
        loaded = null;
    }
    if (!loaded)
        return false;
    loadTrack({ key: to.key, title: to.title, src: loaded.src, href: to.href, peaks: loaded.peaks }, { play: true });
    if (onPage && to.href && location.hash !== to.href) {
        history.replaceState(null, '', to.href);
        window.dispatchEvent(new HashChangeEvent('hashchange'));
    }
    return true;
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
    if (id === queueId)
        return;
    queueId = id;
    queue = orderQueue(items);
    const seq = ++queueSeq;
    emit();
    syncMediaSession();
    if (!fetchTags || items.length < 2 || items.length > TAG_FETCH_LIMIT)
        return;
    Promise.all(items.map((it) => Promise.resolve(fetchTags(it)).catch(() => null))).then((all) => {
        if (seq !== queueSeq)
            return;
        const tags = new Map();
        items.forEach((it, i) => {
            if (!all[i])
                return;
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
    if (!track)
        return false;
    if (delta < 0 && audio.currentTime > RESTART_AFTER) {
        audio.currentTime = 0;
        return true;
    }
    const from = track.key;
    let to = neighbour(queue, from, delta);
    if (!to)
        return false;
    const onPage = [...document.querySelectorAll('.player[data-key]')].some((p) => p.dataset.key === from);
    let loaded = null;
    // A track that can't be prepared is skipped, so one bad file doesn't end the album.
    while (to) {
        try {
            loaded = await to.load();
        }
        catch {
            loaded = null;
        }
        if (loaded || !track || track.key !== from)
            break;
        to = neighbour(queue, to.key, delta);
    }
    if (!to || !loaded || !track || track.key !== from)
        return false; // failed, or you moved on while it loaded
    loadTrack({ key: to.key, title: to.title, src: loaded.src, href: to.href, peaks: loaded.peaks }, { play: true });
    // If the page was showing the track that just changed, move it along (without a history entry per song).
    if (onPage && to.href && location.hash !== to.href) {
        history.replaceState(null, '', to.href);
        window.dispatchEvent(new HashChangeEvent('hashchange'));
    }
    return true;
}
audio.addEventListener('ended', () => { if (getAutoNext())
    step(1); });
// ---- resuming: a paused element can go bad (iOS drops a paused stream's connection), after which
// every play() fails until the page reloads. Resume reloads the same file at the same place instead.
let lastGood = 0; // the last position the track actually played at
let wantPlay = false; // playing, or asked to play, as opposed to paused by someone
let reloads = 0; // reloads since the track last made progress, so a truly broken file can't loop
audio.addEventListener('play', () => { wantPlay = true; });
audio.addEventListener('pause', () => { wantPlay = false; });
audio.addEventListener('timeupdate', () => {
    if (audio.error || audio.currentTime <= 0)
        return;
    if (audio.currentTime > lastGood + 1)
        reloads = 0;
    lastGood = audio.currentTime;
});
/** Load the current track's file again, back at the place it had reached, and play it. */
function reload() {
    if (!track || reloads >= 2)
        return;
    reloads++;
    const at = lastGood;
    audio.src = track.src;
    if (at > 0)
        audio.addEventListener('loadedmetadata', () => { audio.currentTime = at; lastGood = at; }, { once: true });
    audio.play().catch(() => { });
}
/** Play, or carry on after a pause: what every play button and the lock screen's play call. */
export function resume() {
    if (!track || !audio.getAttribute('src'))
        return;
    if (audio.error) {
        reloads = 0;
        reload();
        return;
    }
    audio.play().then(() => { reloads = 0; }, (e) => {
        const name = e?.name;
        // Not allowed: needs a tap, and a reload wouldn't get one. Aborted: a pause or a new track won.
        if (name === 'NotAllowedError' || name === 'AbortError')
            return;
        reloads = 0;
        reload();
    });
}
audio.addEventListener('error', () => {
    if (!track || !audio.getAttribute('src'))
        return;
    // It had been playing: the connection went, not the file. Pick up where it was (now, or when play is next pressed).
    if (lastGood > 0) {
        if (wantPlay)
            reload();
        return;
    }
    // A track that fails to play (a proxy that could not be built, a file the browser can't decode)
    // never reaches 'ended', so move on from it rather than going quiet.
    if (getAutoNext())
        step(1);
});
/** A button that switches auto-next on and off. */
export function autoNextButton(signal) {
    const b = h('button', { type: 'button', class: 'button small auto-next', title: 'Play the next track when this one ends',
        onclick: () => setAutoNext(!getAutoNext()) });
    const paint = () => {
        b.textContent = `auto-next ${getAutoNext() ? 'on' : 'off'}`;
        b.setAttribute('aria-pressed', String(getAutoNext()));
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
/** Add what the file's tags and artwork say to track `key`: kept for when it loads, and shown now if it is playing.
 *  Each call adds to what is known (tags and artwork arrive separately), never replaces it. */
export function setTrackInfo(key, info) {
    knownInfo.set(key, { ...knownInfo.get(key), ...info });
    if (!track || track.key !== key)
        return;
    track = { ...track, ...info };
    syncMediaSession();
    emit(); // the dock and sheet repaint the title and cover
}
const knownInfo = new Map(); // tags can arrive before the track is loaded
// Lock screen, control center and headphone buttons: show the tags and let them drive the one audio element.
function syncMediaSession() {
    if (!('mediaSession' in navigator) || typeof MediaMetadata === 'undefined')
        return;
    // The lock screen only shows skip buttons that have a handler.
    try {
        navigator.mediaSession.setActionHandler('nexttrack', hasNext() ? () => { step(1); } : null);
        navigator.mediaSession.setActionHandler('previoustrack', hasPrevious() ? () => { step(-1); } : null);
    }
    catch { /* not supported here */ }
    if (!track) {
        navigator.mediaSession.metadata = null;
        return;
    }
    navigator.mediaSession.metadata = new MediaMetadata({
        title: track.tagTitle || track.title,
        artist: track.artist || '',
        album: track.album || '',
        artwork: track.artwork || [],
    });
}
if ('mediaSession' in navigator) {
    const handlers = {
        play: () => resume(),
        pause: () => audio.pause(),
        seekbackward: (d) => { audio.currentTime = Math.max(0, audio.currentTime - (d?.seekOffset || 10)); },
        seekforward: (d) => { audio.currentTime = Math.min(audio.duration || Infinity, audio.currentTime + (d?.seekOffset || 10)); },
        // Tell the lock screen where it was dragged to, not audio.currentTime: on iOS that still reads
        // the old time until the seek lands, which snapped the scrubber back (it syncs again on 'seeked').
        seekto: (d) => {
            if (!d || !Number.isFinite(d.seekTime))
                return;
            const to = Math.max(0, Math.min(audio.duration || Infinity, d.seekTime));
            if (d.fastSeek && typeof audio.fastSeek === 'function')
                audio.fastSeek(to);
            else
                audio.currentTime = to;
            syncPosition(to);
        },
    };
    for (const [name, fn] of Object.entries(handlers)) {
        try {
            navigator.mediaSession.setActionHandler(name, fn);
        }
        catch { /* not supported here */ }
    }
}
// iOS only draws a draggable scrubber on the lock screen once it is told the duration and position.
let lastPosSync = 0;
function syncPosition(position = audio.currentTime) {
    if (!('mediaSession' in navigator))
        return;
    // Said outright: left to guess, the lock screen can show playing while paused and run the time on.
    navigator.mediaSession.playbackState = !track ? 'none' : audio.paused ? 'paused' : 'playing';
    if (!navigator.mediaSession.setPositionState)
        return;
    const d = audio.duration;
    try {
        if (!track || !Number.isFinite(d) || d <= 0) {
            navigator.mediaSession.setPositionState();
            return;
        }
        navigator.mediaSession.setPositionState({
            duration: d,
            playbackRate: audio.playbackRate || 1,
            position: Math.min(d, Math.max(0, position)),
        });
    }
    catch { /* not supported here */ }
}
for (const ev of ['loadedmetadata', 'durationchange', 'play', 'pause', 'seeked', 'ratechange', 'emptied']) {
    audio.addEventListener(ev, () => syncPosition());
}
// Re-sync now and then so the lock screen can't drift.
audio.addEventListener('timeupdate', () => {
    const now = Date.now();
    if (now - lastPosSync > 5000) {
        lastPosSync = now;
        syncPosition();
    }
});
export function clearTrack() {
    audio.pause();
    audio.removeAttribute('src');
    audio.load();
    track = null;
    lastGood = 0;
    syncMediaSession();
    emit();
}
const PLAY = '▶︎'; // ︎: the text glyph, not iOS's colour emoji
let dockRefresh = () => { };
/** Call after the page content changes: on wide screens the dock hides itself while the page shows the same track. */
export const refreshDock = () => dockRefresh();
// Colours are read once per theme/highlight change, not per frame.
let themeEpoch = 0;
new MutationObserver(() => { themeEpoch++; })
    .observe(document.documentElement, { attributes: true, attributeFilter: ['class', 'data-theme', 'style'] });
/** Draws the current track's peaks into `canvas`, the played part in the highlight. Returns draw(fraction). */
function waveDrawer(canvas, bar) {
    let wc = null; // cached layout: only changes with the track, the canvas width or the theme
    let colors = null;
    let epoch = -1;
    return (frac) => {
        const peaks = track?.peaks;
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
            return; // nothing visible changed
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
        audio.currentTime = Math.max(0, Math.min(audio.duration || 0, audio.currentTime + d));
    });
}
const isPlaying = () => !audio.paused && !audio.ended;
const togglePlay = () => { if (audio.paused)
    resume();
else
    audio.pause(); };
const trackTitle = () => track?.tagTitle || track?.title || '';
const artSrc = (t) => t?.artwork?.[0]?.src || '';
/** The mini player (always there while a track is loaded) and the full "now playing" sheet it opens. */
export function mountDock() {
    const phone = matchMedia('(max-width: 720px)');
    // In the document, outside #app (which pages replace): iOS only lets the lock screen scrub an
    // element that is in a page. Detached, it showed the track but with a bar you couldn't grab.
    // With no `controls` attribute it takes no space.
    if (!audio.isConnected)
        document.body.append(audio);
    // ---- the mini player ----
    const art = h('div', { class: 'dock-art', 'aria-hidden': 'true' });
    const title = h('div', { class: 'dock-title' });
    const sub = h('div', { class: 'dock-sub muted' });
    const wave = h('canvas', { class: 'dock-wave', 'aria-hidden': 'true' });
    const fill = h('div', { class: 'dock-fill' });
    const bar = h('div', { class: 'dock-bar' }, wave, fill);
    seekable(bar);
    const play = h('button', { type: 'button', class: 'button primary round', onclick: togglePlay }, PLAY);
    const open = h('button', { type: 'button', class: 'dock-open', 'aria-label': 'Open the player' }, art, h('span', { class: 'dock-text' }, title, sub));
    const dock = h('div', { class: 'dock', hidden: true, role: 'region', 'aria-label': 'Now playing' }, open, play, stepButton(1, undefined, 'button small dock-next'), bar);
    const drawDock = waveDrawer(wave, bar);
    // ---- the sheet ----
    const sheetArt = h('div', { class: 'sheet-art', 'aria-hidden': 'true' });
    const sheetLink = h('a', { class: 'sheet-link', title: 'Show this file in the project', onclick: () => closeSheet() });
    const sheetTitle = h('h2', { class: 'sheet-title' }, sheetLink);
    const sheetSub = h('div', { class: 'muted sheet-sub' });
    const sheetWave = h('canvas', { class: 'sheet-wave', 'aria-hidden': 'true' });
    const sheetFill = h('div', { class: 'dock-fill' });
    const sheetBar = h('div', { class: 'sheet-bar' }, sheetWave, sheetFill);
    seekable(sheetBar);
    const drawSheet = waveDrawer(sheetWave, sheetBar);
    const elapsed = h('span', null, '0:00');
    const remaining = h('span', null, '0:00');
    const sheetPlay = h('button', { type: 'button', class: 'button primary round big', onclick: togglePlay }, PLAY);
    const queueList = h('ol', { class: 'queue-list' });
    const queueHead = h('h3', { class: 'queue-head' }, 'queue');
    let sheet = null;
    let sheetAbort = null; // unhooks the sheet's buttons from the player when it closes
    let lastFocus = null;
    const closeSheet = () => {
        if (!sheet)
            return;
        sheet.remove();
        sheet = null;
        sheetAbort?.abort();
        document.body.classList.remove('sheet-open');
        document.removeEventListener('keydown', onKey);
        lastFocus?.focus?.();
    };
    const onKey = (ev) => { if (ev.key === 'Escape')
        closeSheet(); };
    const openSheet = () => {
        if (sheet || !track)
            return;
        lastFocus = document.activeElement;
        sheetAbort = new AbortController();
        const { signal } = sheetAbort;
        const close = h('button', { type: 'button', class: 'button small', 'aria-label': 'Close the player', onclick: closeSheet }, '⌄ close');
        const stop = h('button', { type: 'button', class: 'button small', onclick: () => { closeSheet(); clearTrack(); } }, 'stop');
        const skip = (d) => () => { audio.currentTime = Math.max(0, Math.min(audio.duration || 0, audio.currentTime + d)); };
        sheet = h('div', { class: 'sheet', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Now playing' }, h('div', { class: 'sheet-top' }, close, h('span', { class: 'muted' }, 'now playing'), stop), h('div', { class: 'sheet-scroll' }, sheetArt, sheetTitle, sheetSub, sheetBar, h('div', { class: 'sheet-times' }, elapsed, remaining), h('div', { class: 'sheet-controls' }, stepButton(-1, signal, 'button skip'), h('button', { type: 'button', class: 'button', 'aria-label': 'Back 10 seconds', onclick: skip(-10) }, '−10'), sheetPlay, h('button', { type: 'button', class: 'button', 'aria-label': 'Forward 10 seconds', onclick: skip(10) }, '+10'), stepButton(1, signal, 'button skip')), h('div', { class: 'sheet-opts' }, autoNextButton(signal)), queueHead, queueList));
        document.body.append(sheet);
        document.body.classList.add('sheet-open');
        document.addEventListener('keydown', onKey);
        paintAll();
        close.focus();
    };
    open.addEventListener('click', openSheet);
    const setArt = (el, t) => {
        const src = artSrc(t);
        if (el.dataset.src === src)
            return;
        el.dataset.src = src;
        el.replaceChildren(...(src ? [h('img', { src, alt: '', draggable: 'false' })] : []));
        el.classList.toggle('empty', !src);
    };
    const drawQueue = () => {
        const q = getQueue();
        queueHead.hidden = queueList.hidden = q.length < 2;
        queueList.replaceChildren(...q.map((it) => {
            const cur = track && it.key === track.key;
            const name = it.info?.tagTitle || it.title;
            const by = it.info?.artist || '';
            return h('li', { class: cur ? 'current' : '' }, h('button', { type: 'button', class: 'queue-item', 'aria-current': cur ? 'true' : null, onclick: () => { playKey(it.key); } }, h('span', { class: 'queue-mark', 'aria-hidden': 'true' }, cur ? (isPlaying() ? '▶︎' : '❚❚') : ''), h('span', { class: 'queue-name' }, name, by && h('span', { class: 'muted' }, ` · ${by}`))));
        }));
        queueList.querySelector('.current')?.scrollIntoView?.({ block: 'nearest' });
    };
    const paintTime = () => {
        const d = audio.duration || 0;
        const frac = d ? audio.currentTime / d : 0;
        drawDock(frac);
        fill.style.width = d ? `${frac * 100}%` : '0';
        for (const b of [bar, sheetBar]) {
            b.setAttribute('aria-valuenow', String(Math.round(audio.currentTime)));
            b.setAttribute('aria-valuemax', String(Math.round(d)));
        }
        if (!sheet)
            return;
        drawSheet(frac);
        sheetFill.style.width = d ? `${frac * 100}%` : '0';
        elapsed.textContent = fmtDuration(audio.currentTime);
        remaining.textContent = d ? `-${fmtDuration(Math.max(0, d - audio.currentTime))}` : '';
    };
    const paintAll = () => {
        // Phones: always live while a track is loaded. Wide screens: only when the page isn't showing it.
        const onPage = track && [...document.querySelectorAll('.player[data-key]')].some((p) => p.dataset.key === track.key);
        const shown = !!track && (phone.matches || !onPage);
        dock.hidden = !shown;
        document.body.classList.toggle('has-dock', shown);
        if (!track && sheet)
            closeSheet();
        if (track) {
            title.textContent = trackTitle();
            sub.textContent = [track.artist, track.album].filter(Boolean).join(' · ');
            sub.hidden = !sub.textContent;
            setArt(art, track);
        }
        const playing = isPlaying();
        for (const b of [play, sheetPlay]) {
            b.textContent = playing ? '❚❚' : PLAY;
            b.setAttribute('aria-label', playing ? 'Pause' : 'Play');
        }
        if (sheet && track) {
            sheetLink.textContent = trackTitle();
            if (track.href)
                sheetLink.setAttribute('href', track.href);
            else
                sheetLink.removeAttribute('href');
            sheetSub.textContent = [track.artist, track.album].filter(Boolean).join(' · ');
            setArt(sheetArt, track);
            drawQueue();
        }
        paintTime();
    };
    document.body.append(dock);
    // Page content pads by whatever height the dock measures.
    const syncHeight = () => document.body.style.setProperty('--dock-h', `${dock.offsetHeight}px`);
    new ResizeObserver(syncHeight).observe(dock);
    for (const ev of ['play', 'pause', 'ended'])
        audio.addEventListener(ev, paintAll);
    for (const ev of ['timeupdate', 'loadedmetadata', 'durationchange'])
        audio.addEventListener(ev, paintTime);
    phone.addEventListener?.('change', paintAll);
    onChange(paintAll);
    dockRefresh = paintAll;
    paintAll();
}
