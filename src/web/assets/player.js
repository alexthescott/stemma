import { h } from './dom.js';
import { uiPref, saveUiPref } from './prefs.js';
import { orderQueue, neighbour } from './queue.js';
import { waveformPlateUrl } from './trackart.js';
import { countListen } from './filemeta.js';
export const audio = h('audio', { preload: 'metadata' });
let track = null;
const listeners = new Set();
const emit = () => listeners.forEach((fn) => fn());
export const getTrack = () => track;
export const onChange = (fn, signal) => {
    listeners.add(fn);
    const off = () => listeners.delete(fn);
    signal?.addEventListener('abort', off, { once: true });
    return off;
};
export function loadTrack(t, { play = false } = {}) {
    if (track && track.key === t.key) {
        const moved = t.src !== track.src;
        track = { ...track, listen: t.listen || track.listen, src: t.src, href: t.href, title: t.title, peaks: t.peaks || track.peaks, duration: t.duration || track.duration };
        if (moved) {
            const at = audio.currentTime;
            const playing = !audio.paused && !audio.ended;
            audio.src = t.src;
            if (at > 0)
                seekWhenLoaded(at);
            if (playing || play)
                audio.play().catch(() => { });
        }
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
const TAG_FETCH_LIMIT = 100;
const RESTART_AFTER = 3;
let queue = [];
let queueId = '';
let queueSeq = 0;
export const getAutoNext = () => uiPref('autoNext', 'on', ['on', 'off']) !== 'off';
export function setAutoNext(on) {
    saveUiPref('autoNext', on ? 'on' : 'off');
    emit();
}
export const getQueue = () => queue.map((q) => ({ key: q.key, title: q.title, href: q.href, info: knownInfo.get(q.key) || null }));
function pageShows(key) {
    return [...document.querySelectorAll('.player[data-key]')].some((p) => p.dataset.key === key);
}
function play(to, loaded, pageFollows) {
    loadTrack({ listen: to.listen, key: to.key, title: to.title, src: loaded.src, href: to.href, peaks: loaded.peaks, duration: loaded.duration }, { play: true });
    if (pageFollows && to.href && location.hash !== to.href) {
        history.replaceState(null, '', to.href);
        window.dispatchEvent(new HashChangeEvent('hashchange'));
    }
    return true;
}
export async function playKey(key) {
    const to = queue.find((q) => q.key === key);
    if (!to || (track && track.key === key))
        return !!to;
    const from = track?.key;
    const onPage = pageShows(from);
    let loaded = null;
    try {
        loaded = await to.load();
    }
    catch {
        loaded = null;
    }
    if (!loaded)
        return false;
    return play(to, loaded, onPage);
}
export const hasNext = () => !!(track && neighbour(queue, track.key, 1));
export const hasPrevious = () => !!track;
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
    const onPage = pageShows(from);
    let loaded = null;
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
        return false;
    return play(to, loaded, onPage);
}
audio.addEventListener('ended', () => { if (getAutoNext())
    step(1); });
let lastGood = 0;
let wantPlay = false;
let reloads = 0;
audio.addEventListener('play', () => { wantPlay = true; });
audio.addEventListener('pause', () => { wantPlay = false; });
audio.addEventListener('timeupdate', () => {
    if (audio.error || audio.currentTime <= 0)
        return;
    if (audio.currentTime > lastGood + 1)
        reloads = 0;
    lastGood = audio.currentTime;
});
const LISTEN_SECONDS = 30;
const counted = new Set();
let heard = 0;
let heardAt = 0;
let heardKey = '';
audio.addEventListener('emptied', () => { heard = 0; heardAt = 0; });
audio.addEventListener('timeupdate', () => {
    if (!track?.listen || audio.paused || audio.seeking) {
        heardAt = audio.currentTime;
        return;
    }
    if (heardKey !== track.key) {
        heardKey = track.key;
        heard = 0;
    }
    const step = audio.currentTime - heardAt;
    heardAt = audio.currentTime;
    if (step > 0 && step < 1.5)
        heard += step;
    const need = audio.duration > 0 && audio.duration < LISTEN_SECONDS * 2 ? audio.duration / 2 : LISTEN_SECONDS;
    const key = `${track.listen.project}\u0000${track.listen.hash}`;
    if (heard < need || counted.has(key))
        return;
    counted.add(key);
    countListen(track.listen.project, track.listen.hash).catch(() => counted.delete(key));
});
function seekWhenLoaded(at, then) {
    const src = audio.src;
    audio.addEventListener('loadedmetadata', () => {
        if (audio.src !== src)
            return;
        audio.currentTime = at;
        then?.();
    }, { once: true });
}
function reload() {
    if (!track || reloads >= 2)
        return;
    reloads++;
    const at = lastGood;
    audio.src = track.src;
    if (at > 0)
        seekWhenLoaded(at, () => { lastGood = at; });
    audio.play().catch(() => { });
}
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
        if (name === 'NotAllowedError' || name === 'AbortError')
            return;
        reloads = 0;
        reload();
    });
}
audio.addEventListener('error', () => {
    if (!track || !audio.getAttribute('src'))
        return;
    if (lastGood > 0) {
        if (wantPlay)
            reload();
        return;
    }
    if (getAutoNext())
        step(1);
});
export function autoNextButton(signal) {
    const b = h('button', { type: 'button', class: 'button small auto-next', title: 'play the next track when this one ends',
        onclick: () => setAutoNext(!getAutoNext()) });
    const paint = () => {
        b.textContent = `auto-next ${getAutoNext() ? 'on' : 'off'}`;
        b.setAttribute('aria-pressed', String(getAutoNext()));
    };
    paint();
    onChange(paint, signal);
    return b;
}
export function stepButton(delta, signal, cls = 'button skip') {
    const b = h('button', { type: 'button', class: cls, 'aria-label': delta < 0 ? 'Previous track' : 'Next track', onclick: () => { step(delta); } }, delta < 0 ? '|\u25C0\uFE0E' : '\u25B6\uFE0E|');
    const paint = () => { b.disabled = !(delta < 0 ? hasPrevious() : hasNext()); };
    paint();
    onChange(paint, signal);
    return b;
}
export function setTrackInfo(key, info) {
    knownInfo.set(key, { ...knownInfo.get(key), ...info });
    if (!track || track.key !== key)
        return;
    track = { ...track, ...info };
    syncMediaSession();
    emit();
}
const knownInfo = new Map();
export function lockScreenTrackSkips(nav) {
    const ios = /iPhone|iPad|iPod/.test(nav.userAgent) || (/Mac/.test(nav.platform || '') && (nav.maxTouchPoints || 0) > 1);
    return !ios;
}
function syncMediaSession() {
    if (!('mediaSession' in navigator) || typeof MediaMetadata === 'undefined')
        return;
    const tracks = lockScreenTrackSkips(navigator);
    try {
        navigator.mediaSession.setActionHandler('nexttrack', tracks && hasNext() ? () => { step(1); } : null);
        navigator.mediaSession.setActionHandler('previoustrack', tracks && hasPrevious() ? () => { step(-1); } : null);
    }
    catch { }
    if (!track) {
        navigator.mediaSession.metadata = null;
        return;
    }
    navigator.mediaSession.metadata = new MediaMetadata({
        title: track.tagTitle || track.title,
        artist: track.artist || '',
        album: track.album || '',
        artwork: track.artwork?.length ? track.artwork : track.peaks?.length ? [{ src: waveformPlateUrl(track.key, track.peaks), sizes: '256x256', type: 'image/png' }] : [],
    });
    syncPosition();
}
if ('mediaSession' in navigator) {
    const handlers = {
        play: () => resume(),
        pause: () => audio.pause(),
        seekbackward: (d) => { audio.currentTime = Math.max(0, audio.currentTime - (d?.seekOffset || 10)); },
        seekforward: (d) => { audio.currentTime = Math.min(audio.duration || Infinity, audio.currentTime + (d?.seekOffset || 10)); },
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
        catch { }
    }
}
let lastPosSync = 0;
function syncPosition(position = audio.currentTime) {
    if (!('mediaSession' in navigator))
        return;
    navigator.mediaSession.playbackState = !track ? 'none' : audio.paused ? 'paused' : 'playing';
    if (!navigator.mediaSession.setPositionState)
        return;
    const d = Number.isFinite(audio.duration) && audio.duration > 0 ? audio.duration : (track?.duration ?? NaN);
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
    catch (e) {
        console.warn('[media] setPositionState refused', { d, position, e });
    }
}
window.stemmaMedia = () => ({
    duration: audio.duration, trackDuration: track?.duration, seekable: audio.seekable.length ? [audio.seekable.start(0), audio.seekable.end(0)] : [],
    currentTime: audio.currentTime, paused: audio.paused, rate: audio.playbackRate, src: audio.currentSrc, inDom: audio.isConnected,
    playbackState: navigator.mediaSession?.playbackState, hasSetPositionState: !!navigator.mediaSession?.setPositionState,
});
for (const ev of ['loadedmetadata', 'durationchange', 'canplay', 'playing', 'play', 'pause', 'seeked', 'ratechange', 'emptied']) {
    audio.addEventListener(ev, () => syncPosition());
}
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
