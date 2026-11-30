// One audio element for the whole app, living outside the page content so it keeps playing
// while you move between folders, files and projects. Pages attach views to it (the waveform
// player in the file viewer); a docked bar shows it whenever the current page is not.
import { h } from './dom.js';
import { uiPref, saveUiPref } from './prefs.js';
import { orderQueue, neighbour } from './queue.js';
import type { AudioTags } from './model.js';
import { waveformPlateUrl } from './trackart.js';

/** What the file's tags and artwork add to a track, once they arrive. */
export interface TrackInfo { tagTitle?: string; artist?: string; album?: string; artwork?: MediaImage[] }
export interface Track extends TrackInfo { key: string; title: string; src: string; href?: string; peaks?: number[]; duration?: number }
export type LoadedTrack = { src: string; peaks?: number[]; duration?: number };
export interface QueueItem { key: string; path: string; title: string; href?: string; load: () => Promise<LoadedTrack | null> }

export const audio = h('audio', { preload: 'metadata' });
let track: Track | null = null; // { key, title, src, href }
const listeners = new Set<() => void>();
const emit = () => listeners.forEach((fn) => fn());

export const getTrack = () => track;
/** Calls `fn` whenever the track, the queue or the auto-next setting changes. Pass an AbortSignal to unhook it with a view. */
export const onChange = (fn: () => void, signal?: AbortSignal) => {
  listeners.add(fn);
  const off = () => listeners.delete(fn);
  signal?.addEventListener('abort', off, { once: true });
  return off;
};

/** Make `t` the current track. The same track again changes nothing (position and play state stay).
 *  A different one replaces it, and starts playing if something was already playing. */
export function loadTrack(t: Track, { play = false }: { play?: boolean } = {}) {
  if (track && track.key === t.key) {
    // Same content from another place (the synced folder's copy came or went): switch to it where
    // it had got to, playing if it was, rather than keep asking an address that may now refuse.
    const moved = t.src !== track.src;
    track = { ...track, src: t.src, href: t.href, title: t.title, peaks: t.peaks || track.peaks, duration: t.duration || track.duration };
    if (moved) {
      const at = audio.currentTime;
      const playing = !audio.paused && !audio.ended;
      audio.src = t.src;
      if (at > 0) audio.addEventListener('loadedmetadata', () => { audio.currentTime = at; }, { once: true });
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

// ---- the queue: the audio files of the folder being viewed, in album order ----
const TAG_FETCH_LIMIT = 100; // a folder of hundreds of samples is not an album: name order, no tag lookups
const RESTART_AFTER = 3;     // "previous" restarts the track when it is further in than this many seconds
let queue: QueueItem[] = [];     // [{ key, path, title, href, load }] in play order
let queueId = '';
let queueSeq = 0;

export const getAutoNext = () => uiPref('autoNext', 'on', ['on', 'off']) !== 'off';
export function setAutoNext(on: boolean) {
  saveUiPref('autoNext', on ? 'on' : 'off');
  emit();
}
/** The queue in play order: [{ key, title, href, info }], `info` being the file's tags when known. */
export const getQueue = () => queue.map((q) => ({ key: q.key, title: q.title, href: q.href, info: knownInfo.get(q.key) || null }));
/** Play the queue item with `key` (a tap in the queue list). Returns false if it can't be played. */
export async function playKey(key: string) {
  const to = queue.find((q) => q.key === key);
  if (!to || (track && track.key === key)) return !!to;
  const from = track?.key;
  const onPage = [...document.querySelectorAll<HTMLElement>('.player[data-key]')].some((p) => p.dataset.key === from);
  let loaded: LoadedTrack | null = null;
  try { loaded = await to.load(); } catch { loaded = null; }
  if (!loaded) return false;
  loadTrack({ key: to.key, title: to.title, src: loaded.src, href: to.href, peaks: loaded.peaks, duration: loaded.duration }, { play: true });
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

/** Play the next (step 1) or previous (step -1) track of the queue. Returns false if there is none. */
export async function step(delta: number) {
  if (!track) return false;
  if (delta < 0 && audio.currentTime > RESTART_AFTER) { audio.currentTime = 0; return true; }
  const from = track.key;
  let to = neighbour(queue, from, delta);
  if (!to) return false;
  const onPage = [...document.querySelectorAll<HTMLElement>('.player[data-key]')].some((p) => p.dataset.key === from);
  let loaded: LoadedTrack | null = null;
  // A track that can't be prepared is skipped, so one bad file doesn't end the album.
  while (to) {
    try { loaded = await to.load(); } catch { loaded = null; }
    if (loaded || !track || track.key !== from) break;
    to = neighbour(queue, to.key, delta);
  }
  if (!to || !loaded || !track || track.key !== from) return false; // failed, or you moved on while it loaded
  loadTrack({ key: to.key, title: to.title, src: loaded.src, href: to.href, peaks: loaded.peaks, duration: loaded.duration }, { play: true });
  // If the page was showing the track that just changed, move it along (without a history entry per song).
  if (onPage && to.href && location.hash !== to.href) {
    history.replaceState(null, '', to.href);
    window.dispatchEvent(new HashChangeEvent('hashchange'));
  }
  return true;
}

audio.addEventListener('ended', () => { if (getAutoNext()) step(1); });

// ---- resuming: a paused element can go bad (iOS drops a paused stream's connection), after which
// every play() fails until the page reloads. Resume reloads the same file at the same place instead.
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

/** Load the current track's file again, back at the place it had reached, and play it. */
function reload() {
  if (!track || reloads >= 2) return;
  reloads++;
  const at = lastGood;
  audio.src = track.src;
  if (at > 0) audio.addEventListener('loadedmetadata', () => { audio.currentTime = at; lastGood = at; }, { once: true });
  audio.play().catch(() => {});
}

/** Play, or carry on after a pause: what every play button and the lock screen's play call. */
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
  // It had been playing: the connection went, not the file. Pick up where it was (now, or when play is next pressed).
  if (lastGood > 0) { if (wantPlay) reload(); return; }
  // A track that fails to play (a proxy that could not be built, a file the browser can't decode)
  // never reaches 'ended', so move on from it rather than going quiet.
  if (getAutoNext()) step(1);
});

/** A button that switches auto-next on and off. */
export function autoNextButton(signal?: AbortSignal) {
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
export function stepButton(delta: number, signal: AbortSignal | undefined, cls = 'button skip') {
  const b = h('button', { type: 'button', class: cls, 'aria-label': delta < 0 ? 'Previous track' : 'Next track', onclick: () => { step(delta); } }, delta < 0 ? '|\u25C0\uFE0E' : '\u25B6\uFE0E|');
  const paint = () => { b.disabled = !(delta < 0 ? hasPrevious() : hasNext()); };
  paint();
  onChange(paint, signal);
  return b;
}

/** Add what the file's tags and artwork say to track `key`: kept for when it loads, and shown now if it is playing.
 *  Each call adds to what is known (tags and artwork arrive separately), never replaces it. */
export function setTrackInfo(key: string, info: TrackInfo) {
  knownInfo.set(key, { ...knownInfo.get(key), ...info });
  if (!track || track.key !== key) return;
  track = { ...track, ...info };
  syncMediaSession();
  emit(); // the dock and sheet repaint the title and cover
}
const knownInfo = new Map<string, TrackInfo>(); // tags can arrive before the track is loaded

// Lock screen, control center and headphone buttons: show the tags and let them drive the one audio element.
function syncMediaSession() {
  if (!('mediaSession' in navigator) || typeof MediaMetadata === 'undefined') return;
  // The lock screen only shows skip buttons that have a handler.
  try {
    navigator.mediaSession.setActionHandler('nexttrack', hasNext() ? () => { step(1); } : null);
    navigator.mediaSession.setActionHandler('previoustrack', hasPrevious() ? () => { step(-1); } : null);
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
    // Tell the lock screen where it was dragged to, not audio.currentTime: on iOS that still reads
    // the old time until the seek lands, which snapped the scrubber back (it syncs again on 'seeked').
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
  // The element can report Infinity or NaN for a while (a stream whose length the browser can't tell);
  // the OS only draws a timeline for a finite duration, so fall back to the one the server measured.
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
