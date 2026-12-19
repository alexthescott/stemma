import { h } from './dom.js';
import { uiPref, saveUiPref } from './prefs.js';
import { orderQueue, neighbour } from './queue.js';
import type { AudioTags } from './model.js';
import { waveformPlateUrl } from './trackart.js';
import { countListen } from './filemeta.js';

export interface TrackInfo { tagTitle?: string; artist?: string; album?: string; artwork?: MediaImage[] }
/** Where a play is counted: the project and the file's content hash. */
export interface ListenRef { project: string; hash: string }
export interface Track extends TrackInfo { listen?: ListenRef; key: string; title: string; src: string; href?: string; peaks?: number[]; duration?: number }
export type LoadedTrack = { src: string; peaks?: number[]; duration?: number };
export interface QueueItem { listen?: ListenRef; key: string; path: string; title: string; href?: string; load: () => Promise<LoadedTrack | null> }

export const audio = h('audio', { preload: 'metadata' });
let track: Track | null = null;
const listeners = new Set<() => void>();
const emit = () => listeners.forEach((fn) => fn());

export const getTrack = () => track;
/** Calls `fn` on any change of track, queue or auto-next; `signal` unhooks it. */
export const onChange = (fn: () => void, signal?: AbortSignal) => {
  listeners.add(fn);
  const off = () => listeners.delete(fn);
  signal?.addEventListener('abort', off, { once: true });
  return off;
};

/** The same track again changes nothing; a different one starts playing if something was playing. */
export function loadTrack(t: Track, { play = false }: { play?: boolean } = {}) {
  if (track && track.key === t.key) {
    // Same content from another place (the synced copy came or went): carry on where it was rather
    // than keep asking an address that may now refuse.
    const moved = t.src !== track.src;
    track = { ...track, listen: t.listen || track.listen, src: t.src, href: t.href, title: t.title, peaks: t.peaks || track.peaks, duration: t.duration || track.duration };
    if (moved) {
      const at = audio.currentTime;
      const playing = !audio.paused && !audio.ended;
      audio.src = t.src;
      if (at > 0) seekWhenLoaded(at);
      if (playing || play) audio.play().catch(() => {});
    }
    syncMediaSession();
    emit();
    return;
  }
  const wasPlaying = !audio.paused && !audio.ended;
  track = { ...t, ...knownInfo.get(t.key) };
  lastGood = 0;
  audio.src = t.src;
  if (wasPlaying || play) audio.play().catch(() => {});
  syncMediaSession();
  emit();
}

const TAG_FETCH_LIMIT = 100; // a folder of hundreds of samples is not an album: name order, no tag lookups
const RESTART_AFTER = 3;     // "previous" restarts the track when it is further in than this many seconds
let queue: QueueItem[] = [];
let queueId = '';
let queueSeq = 0;

export const getAutoNext = () => uiPref('autoNext', 'on', ['on', 'off']) !== 'off';
export function setAutoNext(on: boolean) {
  saveUiPref('autoNext', on ? 'on' : 'off');
  emit();
}
/** `info` is the file's tags when known. */
export const getQueue = () => queue.map((q) => ({ key: q.key, title: q.title, href: q.href, info: knownInfo.get(q.key) || null }));
/** Whether a player on the page is showing `key`. */
function pageShows(key: string | undefined) {
  return [...document.querySelectorAll<HTMLElement>('.player[data-key]')].some((p) => p.dataset.key === key);
}

/** Starts `to`. If the page showed the track it replaces, the page moves along too (without a
  *  history entry per song). */
function play(to: QueueItem, loaded: LoadedTrack, pageFollows: boolean) {
  loadTrack({ listen: to.listen, key: to.key, title: to.title, src: loaded.src, href: to.href, peaks: loaded.peaks, duration: loaded.duration }, { play: true });
  if (pageFollows && to.href && location.hash !== to.href) {
    history.replaceState(null, '', to.href);
    window.dispatchEvent(new HashChangeEvent('hashchange'));
  }
  return true;
}

/** False if the item can't be played. */
export async function playKey(key: string) {
  const to = queue.find((q) => q.key === key);
  if (!to || (track && track.key === key)) return !!to;
  const from = track?.key;
  const onPage = pageShows(from);
  let loaded: LoadedTrack | null = null;
  try { loaded = await to.load(); } catch { loaded = null; }
  if (!loaded) return false;
  return play(to, loaded, onPage);
}
export const hasNext = () => !!(track && neighbour(queue, track.key, 1));
export const hasPrevious = () => !!track; // on the first track, "previous" restarts it

/** The same `id` (one folder of one version) again changes nothing. Usable at once in name order,
  *  re-sorted by disc and track tags as `fetchTags` resolves. */
export function setQueue<T extends QueueItem>(id: string, items: T[], fetchTags?: (item: T) => Promise<AudioTags | null>) {
  if (id === queueId) return;
  queueId = id;
  queue = orderQueue(items);
  const seq = ++queueSeq;
  emit();
  syncMediaSession();
  if (!fetchTags || items.length < 2 || items.length > TAG_FETCH_LIMIT) return;
  Promise.all(items.map((it) => Promise.resolve(fetchTags(it)).catch(() => null))).then((all) => {
    if (seq !== queueSeq) return;
    const tags = new Map<string, AudioTags>();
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

/** `delta` is 1 or -1; false if there is no track that way. */
export async function step(delta: number) {
  if (!track) return false;
  if (delta < 0 && audio.currentTime > RESTART_AFTER) { audio.currentTime = 0; return true; }
  const from = track.key;
  let to = neighbour(queue, from, delta);
  if (!to) return false;
  const onPage = pageShows(from);
  let loaded: LoadedTrack | null = null;
  // A track that can't be prepared is skipped, so one bad file doesn't end the album.
  while (to) {
    try { loaded = await to.load(); } catch { loaded = null; }
    if (loaded || !track || track.key !== from) break;
    to = neighbour(queue, to.key, delta);
  }
  if (!to || !loaded || !track || track.key !== from) return false; // failed, or you moved on while it loaded
  return play(to, loaded, onPage);
}

audio.addEventListener('ended', () => { if (getAutoNext()) step(1); });

// iOS drops a paused stream's connection and every play() then fails until reload: resume
// reloads the same file at the same place instead.
let lastGood = 0;     // the last position the track actually played at
let wantPlay = false; // playing, or asked to play, as opposed to paused by someone
let reloads = 0;      // reloads since the track last made progress, so a truly broken file can't loop
audio.addEventListener('play', () => { wantPlay = true; });
audio.addEventListener('pause', () => { wantPlay = false; });
audio.addEventListener('timeupdate', () => {
  if (audio.error || audio.currentTime <= 0) return;
  if (audio.currentTime > lastGood + 1) reloads = 0;
  lastGood = audio.currentTime;
});

// A play counts after 30 seconds actually heard (half of a shorter track), once per page session
// per file. Seeking adds nothing: only small steps of the clock while playing are summed.
const LISTEN_SECONDS = 30;
const counted = new Set<string>();
let heard = 0;
let heardAt = 0;
let heardKey = '';
audio.addEventListener('emptied', () => { heard = 0; heardAt = 0; });
audio.addEventListener('timeupdate', () => {
  if (!track?.listen || audio.paused || audio.seeking) { heardAt = audio.currentTime; return; }
  if (heardKey !== track.key) { heardKey = track.key; heard = 0; }
  const step = audio.currentTime - heardAt;
  heardAt = audio.currentTime;
  if (step > 0 && step < 1.5) heard += step;
  const need = audio.duration > 0 && audio.duration < LISTEN_SECONDS * 2 ? audio.duration / 2 : LISTEN_SECONDS;
  const key = `${track.listen.project}\u0000${track.listen.hash}`;
  if (heard < need || counted.has(key)) return;
  counted.add(key);
  countListen(track.listen.project, track.listen.hash).catch(() => counted.delete(key));
});

/** Seeks to `at` once this source's metadata is in. Another track set before then is left alone:
 *  the listener would otherwise fire on it and jump it to the old position. */
function seekWhenLoaded(at: number, then?: () => void) {
  const src = audio.src;
  audio.addEventListener('loadedmetadata', () => {
    if (audio.src !== src) return;
    audio.currentTime = at;
    then?.();
  }, { once: true });
}

function reload() {
  if (!track || reloads >= 2) return;
  reloads++;
  const at = lastGood;
  audio.src = track.src;
  if (at > 0) seekWhenLoaded(at, () => { lastGood = at; });
  audio.play().catch(() => {});
}

export function resume() {
  if (!track || !audio.getAttribute('src')) return;
  if (audio.error) { reloads = 0; reload(); return; }
  audio.play().then(() => { reloads = 0; }, (e: unknown) => {
    const name = (e as DOMException)?.name;
    // Not allowed: needs a tap, and a reload wouldn't get one. Aborted: a pause or a new track won.
    if (name === 'NotAllowedError' || name === 'AbortError') return;
    reloads = 0;
    reload();
  });
}

audio.addEventListener('error', () => {
  if (!track || !audio.getAttribute('src')) return;
  // It had been playing: the connection went, not the file. Pick up where it was.
  if (lastGood > 0) { if (wantPlay) reload(); return; }
  // A track that fails to play never reaches 'ended': move on rather than go quiet.
  if (getAutoNext()) step(1);
});

export function autoNextButton(signal?: AbortSignal) {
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

/** Inert when there is no track that way. */
export function stepButton(delta: number, signal: AbortSignal | undefined, cls = 'button skip') {
  const b = h('button', { type: 'button', class: cls, 'aria-label': delta < 0 ? 'Previous track' : 'Next track', onclick: () => { step(delta); } }, delta < 0 ? '|\u25C0\uFE0E' : '\u25B6\uFE0E|');
  const paint = () => { b.disabled = !(delta < 0 ? hasPrevious() : hasNext()); };
  paint();
  onChange(paint, signal);
  return b;
}

/** Adds to what is known of track `key` (tags and artwork arrive separately), never replaces it. */
export function setTrackInfo(key: string, info: TrackInfo) {
  knownInfo.set(key, { ...knownInfo.get(key), ...info });
  if (!track || track.key !== key) return;
  track = { ...track, ...info };
  syncMediaSession();
  emit();
}
const knownInfo = new Map<string, TrackInfo>(); // tags can arrive before the track is loaded

/** False on iPhone and iPad (iPadOS reports itself as a Mac with touch). */
export function lockScreenTrackSkips(nav: { userAgent: string; platform?: string; maxTouchPoints?: number }) {
  const ios = /iPhone|iPad|iPod/.test(nav.userAgent) || (/Mac/.test(nav.platform || '') && (nav.maxTouchPoints || 0) > 1);
  return !ios;
}

function syncMediaSession() {
  if (!('mediaSession' in navigator) || typeof MediaMetadata === 'undefined') return;
  // The lock screen only shows skip buttons that have a handler.
  // why: docs/decisions/2026-11-30-web-audio-player.md, "Decision" (iOS: a track handler freezes the scrubber)
  const tracks = lockScreenTrackSkips(navigator);
  try {
    navigator.mediaSession.setActionHandler('nexttrack', tracks && hasNext() ? () => { step(1); } : null);
    navigator.mediaSession.setActionHandler('previoustrack', tracks && hasPrevious() ? () => { step(-1); } : null);
  } catch { /* not supported here */ }
  if (!track) { navigator.mediaSession.metadata = null; return; }
  navigator.mediaSession.metadata = new MediaMetadata({
    title: track.tagTitle || track.title,
    artist: track.artist || '',
    album: track.album || '',
    // No cover in the file: the lock screen gets the dithered picture of the sound (once peaks are known).
    artwork: track.artwork?.length ? track.artwork : track.peaks?.length ? [{ src: waveformPlateUrl(track.key, track.peaks), sizes: '256x256', type: 'image/png' }] : [],
  });
  syncPosition(); // new metadata can reset the OS's timeline (Windows does); say where we are again
}

if ('mediaSession' in navigator) {
  const handlers: Partial<Record<MediaSessionAction, MediaSessionActionHandler>> = {
    play: () => resume(),
    pause: () => audio.pause(),
    seekbackward: (d) => { audio.currentTime = Math.max(0, audio.currentTime - (d?.seekOffset || 10)); },
    seekforward: (d) => { audio.currentTime = Math.min(audio.duration || Infinity, audio.currentTime + (d?.seekOffset || 10)); },
    // Report the dragged-to time, not audio.currentTime: on iOS that reads the old time until the
    // seek lands, snapping the scrubber back.
    seekto: (d) => {
      if (!d || !Number.isFinite(d.seekTime)) return;
      const to = Math.max(0, Math.min(audio.duration || Infinity, d.seekTime!));
      if (d.fastSeek && typeof audio.fastSeek === 'function') audio.fastSeek(to);
      else audio.currentTime = to;
      syncPosition(to);
    },
  };
  for (const [name, fn] of Object.entries(handlers)) {
    try { navigator.mediaSession.setActionHandler(name as MediaSessionAction, fn); } catch { /* not supported here */ }
  }
}

// iOS only draws a draggable scrubber on the lock screen once it is told the duration and position.
let lastPosSync = 0;
function syncPosition(position = audio.currentTime) {
  if (!('mediaSession' in navigator)) return;
  // Said outright: left to guess, the lock screen can show playing while paused and run the time on.
  navigator.mediaSession.playbackState = !track ? 'none' : audio.paused ? 'paused' : 'playing';
  if (!navigator.mediaSession.setPositionState) return;
  // The element can report Infinity or NaN for a while, and the OS only draws a timeline for a
  // finite duration: fall back to the one the server measured.
  const d = Number.isFinite(audio.duration) && audio.duration > 0 ? audio.duration : (track?.duration ?? NaN);
  try {
    if (!track || !Number.isFinite(d) || d <= 0) { navigator.mediaSession.setPositionState(); return; }
    navigator.mediaSession.setPositionState({
      duration: d,
      playbackRate: audio.playbackRate || 1,
      position: Math.min(d, Math.max(0, position)),
    });
  } catch (e) { console.warn('[media] setPositionState refused', { d, position, e }); }
}
// For triage: run `stemmaMedia()` in the browser console while a track plays.
(window as unknown as Record<string, unknown>).stemmaMedia = () => ({
  duration: audio.duration, trackDuration: track?.duration, seekable: audio.seekable.length ? [audio.seekable.start(0), audio.seekable.end(0)] : [],
  currentTime: audio.currentTime, paused: audio.paused, rate: audio.playbackRate, src: audio.currentSrc, inDom: audio.isConnected,
  playbackState: navigator.mediaSession?.playbackState, hasSetPositionState: !!navigator.mediaSession?.setPositionState,
});
for (const ev of ['loadedmetadata', 'durationchange', 'canplay', 'playing', 'play', 'pause', 'seeked', 'ratechange', 'emptied']) {
  audio.addEventListener(ev, () => syncPosition());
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
  lastGood = 0;
  syncMediaSession();
  emit();
}
