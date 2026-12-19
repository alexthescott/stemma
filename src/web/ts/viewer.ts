import { h, clear, fmtBytes, shortId } from './dom.js';
import { answers, getTextUpTo, urls } from './api.js';
import { fetchPreview } from './previews.js';
import { renderMarkdown } from './markdown.js';
import { waveformPlayer } from './waveform.js';
import { asWaveform, peekWave, rememberWave } from './waveprefetch.js';
import { trackKey } from './queue.js';
import { loadTrack, setTrackInfo, setQueue } from './player.js';
import { refreshDock } from './dock.js';
import { localSource } from './localplay.js';
import { keepTrackButton, keptSource } from './offline.js';
import { openPublicLinks } from './sharelinks.js';
import type { AudioProbe, TreeEntry } from './model.js';

export interface ViewedEntry extends TreeEntry { displayName?: string }
export interface AudioSibling { path: string; origin: string; file_hash: string; size: number; href: string }
/** `pinned`: the page was opened on this version on purpose (an older one), not on a line's newest. */
export interface ViewerOptions { project: string; ref: string; entry: ViewedEntry; folderCover: string | null; siblings: AudioSibling[] | null; pinned?: boolean; canShare?: boolean }

let viewSeq = 0; // a newer viewer makes slower, older ones give up

const TEXT_PREVIEW_LIMIT = 1024 * 1024;
const BROWSER_IMAGES = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'avif']);
const ext = (path: string) => (path.includes('.') ? path.split('.').pop()!.toLowerCase() : '');

export function icon(entryOrKind: string | undefined) {
  switch (entryOrKind) {
    case 'dir': return '\u{1F4C1}';
    case 'image': return '\u{1F5BC}️';
    case 'audio': return '\u{1F3B5}';
    case 'video': return '\u{1F3AC}';
    case 'text': return '\u{1F4C4}';
    case 'pdf': return '\u{1F4D1}';
    default: return '\u{1F4E6}';
  }
}

export function renderViewer(container: HTMLElement, { project, ref, entry, folderCover, siblings, pinned = false, canShare = false }: ViewerOptions) {
  const seq = ++viewSeq;
  clear(container);
  const name = (entry.displayName || entry.path).split('/').pop()!;
  const body = h('div', { class: 'viewer-body' });
  container.append(
    h('div', { class: 'viewer-head' },
      h('h2', null, name),
      h('div', { class: 'muted' }, `${fmtBytes(entry.size)} · ${shortId(entry.file_hash)}`),
      h('a', { class: 'button primary', href: urls.file(project, ref, entry.path, true) }, 'download'),
      entry.kind === 'audio' ? keepTrackButton(project, ref, entry.path, entry.file_hash, entry.size) : null,
      canShare ? h('button', { type: 'button', class: 'button public-link', onclick: () => { void openPublicLinks(project, entry.path); } }, 'public link\u2026') : null),
    body);

  const fileUrl = urls.file(project, ref, entry.path);
  const e = ext(entry.path);
  if (entry.kind === 'image') showImage(body, project, ref, entry, fileUrl, e);
  else if (entry.kind === 'audio') showAudio(body, project, ref, entry, fileUrl, () => seq === viewSeq, folderCover, siblings, pinned);
  else if (entry.kind === 'video') body.append(h('video', { controls: true, preload: 'metadata', src: fileUrl, class: 'media' }));
  else if (entry.kind === 'text') showText(body, entry, fileUrl, e);
  else if (entry.kind === 'pdf') showPdf(body, name, fileUrl);
  else body.append(h('div', { class: 'placeholder big' }, icon('other'), h('p', null, 'no preview for this file type.')));
}

// The browser's own PDF viewer, framed. Phones often show only the first page in a frame,
// so there is always a plain link to open it full size.
function showPdf(body: HTMLElement, name: string, fileUrl: string) {
  body.append(
    h('iframe', { class: 'media pdf', src: fileUrl, title: name }),
    h('p', { class: 'muted status-note' },
      h('a', { href: fileUrl, target: '_blank', rel: 'noopener' }, 'open in a new tab')));
}

function pendingNote(text: string) {
  return h('p', { class: 'muted status-note' }, text);
}

async function showImage(body: HTMLElement, project: string, ref: string, entry: ViewedEntry, fileUrl: string, e: string) {
  if (BROWSER_IMAGES.has(e)) {
    body.append(h('img', { class: 'media image', src: fileUrl, alt: entry.path }));
    return;
  }
  const note = pendingNote('preparing preview…');
  const img = h('img', { class: 'media image', alt: entry.path, hidden: true });
  body.append(note, img);
  const { state, res } = await fetchPreview(urls.preview(project, ref, entry.path, 'thumb1024'));
  if (state === 'ready') {
    const blob = await res.blob();
    if (!img.isConnected) return; // moved on to another file while it was fetched
    // Released once shown, or every RAW or HEIC looked at keeps a 1024px image in memory (iOS).
    const url = URL.createObjectURL(blob);
    img.addEventListener('load', () => URL.revokeObjectURL(url), { once: true });
    img.addEventListener('error', () => URL.revokeObjectURL(url), { once: true });
    img.src = url;
    img.hidden = false;
    note.remove();
  } else {
    note.textContent = state === 'failed' ? 'preview failed. you can still download the file.' : 'no preview available.';
  }
}

// Formats browsers play as they are: the server never builds a playback copy for these, so there
// is nothing to ask for (mirrors `browser_friendly` in src/preview/audio.rs).
const BROWSER_AUDIO = new Set(['mp3', 'm4a', 'aac', 'ogg', 'oga', 'opus']);

// Everything goes in via textContent.
function audioDetails(m: AudioProbe) {
  const bits: string[] = [];
  if (m.codec) bits.push(String(m.codec).toUpperCase());
  if (m.sample_rate) bits.push(`${+(m.sample_rate / 1000).toFixed(1)} kHz`);
  if (m.bits_per_sample) bits.push(`${m.bits_per_sample}-bit`);
  if (m.channels) bits.push(m.channels === 1 ? 'mono' : m.channels === 2 ? 'stereo' : `${m.channels} ch`);
  if (m.bit_rate) bits.push(`${Math.round(m.bit_rate / 1000)} kbps`);
  const tags = Object.entries(m.tags || {}).map(([k, v]) => `${k}: ${v}`);
  const box = h('div', { class: 'audio-details' });
  if (bits.length) box.append(h('p', { class: 'muted' }, bits.join(' · ')));
  if (tags.length) box.append(h('p', { class: 'muted' }, tags.join(' · ')));
  return box.childNodes.length ? box : null;
}

async function findArtwork(project: string, ref: string, path: string, folderCover: string | null) {
  const abs = (u: string) => new URL(u, location.href).href;
  const cover = urls.preview(project, ref, path, 'cover');
  let r = await fetchPreview(cover);
  if (r.state === 'ready') { await r.res.arrayBuffer(); return [{ src: abs(cover), sizes: '512x512' }]; }
  if (!folderCover) return null;
  const thumb = urls.preview(project, ref, folderCover, 'thumb1024');
  r = await fetchPreview(thumb);
  if (r.state !== 'ready') return null;
  await r.res.arrayBuffer();
  return [{ src: abs(thumb), sizes: '1024x1024' }];
}

// The synced folder's copy if here, else the original, or the compressed copy for formats browsers
// can't play. Asking makes the server build that copy: call only for a file about to play.
async function playbackSource(project: string, ref: string, path: string, hash: string, size: number, pinned: boolean) {
  const kept = await keptSource(project, ref, path, hash);
  if (kept) return kept;
  const local = await localSource({ project, path, hash, size, snapshot: ref, pinned });
  if (local) return local;
  const fileUrl = urls.file(project, ref, path);
  if (BROWSER_AUDIO.has(ext(path))) return fileUrl;
  const proxy = urls.preview(project, ref, path, 'audio');
  return (await answers(proxy)) ? proxy : fileUrl;
}

function offerQueue(project: string, ref: string, siblings: AudioSibling[] | null, folderCover: string | null, pinned: boolean) {
  if (!siblings || siblings.length < 2) return;
  const id = [project, ref, ...siblings.map((s) => s.file_hash)].join('\u0000');
  const items = siblings.map((s) => ({
    listen: { project, hash: s.file_hash }, key: trackKey(s.file_hash, s.origin), path: s.path, title: s.path.split('/').pop()!, href: s.href, origin: s.origin,
    load: async () => {
      // Auto-next can move on while this page shows another file, so the track brings its own artwork.
      // It never holds up playback.
      findArtwork(project, ref, s.origin, folderCover)
        .then((artwork) => { if (artwork) setTrackInfo(trackKey(s.file_hash, s.origin), { artwork }); }).catch(() => {});
      const wave = peekWave(s.file_hash);
      return { src: await playbackSource(project, ref, s.origin, s.file_hash, s.size, pinned), peaks: wave?.peaks, duration: wave?.duration };
    },
  }));
  const fetchTags = async (it: { origin: string }) => {
    const r = await fetchPreview(urls.preview(project, ref, it.origin, 'meta'));
    if (r.state !== 'ready') return null;
    return (await r.res.json()).tags || null;
  };
  setQueue(id, items, fetchTags);
}

async function showAudio(body: HTMLElement, project: string, ref: string, entry: ViewedEntry, fileUrl: string, current: () => boolean, folderCover: string | null, siblings: AudioSibling[] | null, pinned: boolean) {
  offerQueue(project, ref, siblings, folderCover, pinned);
  // Everything gets its final size now, so nothing moves as data arrives or on to the next file.
  const details = h('div', { class: 'audio-details' });
  const player = waveformPlayer({ key: trackKey(entry.file_hash, entry.path), status: 'generating waveform\u2026', loading: true });
  body.append(player, details);
  refreshDock();
  // Metadata arrives on its own schedule; it never blocks or breaks the player.
  fetchPreview(urls.preview(project, ref, entry.path, 'meta')).then(async (r) => {
    if (r.state !== 'ready' || !current()) return;
    const meta: AudioProbe = await r.res.json();
    const box = audioDetails(meta);
    if (box) details.replaceChildren(...box.childNodes);
    const t = meta.tags || {};
    // Tags go to the lock screen / media controls; the file name stays the fallback title.
    setTrackInfo(trackKey(entry.file_hash, entry.path), { tagTitle: t.title, artist: t.artist, album: t.album });
  }).catch(() => {});
  // Kept by track even after you move on: it is this file's art whenever it plays.
  findArtwork(project, ref, entry.path, folderCover).then((artwork) => {
    if (artwork) setTrackInfo(trackKey(entry.file_hash, entry.path), { artwork });
  }).catch(() => {});
  // Scrolling past this file may already have loaded its waveform: then no waveform request is needed.
  const warm = peekWave(entry.file_hash);
  const key = trackKey(entry.file_hash, entry.path);
  const title = entry.path.split('/').pop()!;
  // The waveform is slow to build (ffmpeg decodes the whole file), so the track starts without it
  // and the peaks are added when they arrive. Only a format browsers cannot play waits, for its proxy.
  const wavePromise = warm ? null : fetchPreview(urls.preview(project, ref, entry.path, 'waveform'));
  const local = await localSource({ project, path: entry.path, hash: entry.file_hash, size: entry.size, snapshot: ref, pinned });
  if (!current()) return;
  const kept = local ? null : await keptSource(project, ref, entry.path, entry.file_hash);
  if (!current()) return;
  let src = local ?? kept ?? fileUrl;
  if (!local && !kept && !BROWSER_AUDIO.has(ext(entry.path))) {
    const proxy = urls.preview(project, ref, entry.path, 'audio');
    const built = await answers(proxy);
    if (!current()) return;
    if (built) src = proxy;
  }
  loadTrack({ listen: { project, hash: entry.file_hash }, key, title, src, href: location.hash, peaks: warm?.peaks, duration: warm?.duration });
  if (warm) {
    player.setData({ peaks: warm.peaks, duration: warm.duration });
    refreshDock();
    return;
  }
  refreshDock();
  const wave = await wavePromise!;
  if (!current()) return;
  if (wave.state !== 'ready') {
    player.setData({ peaks: new Array(200).fill(0.04), duration: 0 });
    player.setStatus(wave.state === 'failed' ? 'waveform unavailable (preview failed).' : 'waveform unavailable.');
    refreshDock();
    return;
  }
  let data;
  try { data = asWaveform(await wave.res.json()); } catch {
    if (!current()) return;
    player.setData({ peaks: new Array(200).fill(0.04), duration: 0 });
    player.setStatus('waveform unavailable.');
    refreshDock();
    return;
  }
  if (!current()) return;
  rememberWave(entry.file_hash, { peaks: data.peaks, duration: data.duration });
  // Content-addressed: the same audio in another version or fork is the same track.
  loadTrack({ listen: { project, hash: entry.file_hash }, key, title, src, href: location.hash, peaks: data.peaks, duration: data.duration });
  player.setData({ peaks: data.peaks, duration: data.duration });
  refreshDock();
}

async function showText(body: HTMLElement, entry: ViewedEntry, fileUrl: string, e: string) {
  const pre = h('pre', { class: 'text-preview' }, 'loading…');
  body.append(pre);
  try {
    const text = await getTextUpTo(fileUrl, TEXT_PREVIEW_LIMIT);
    const truncated = entry.size > TEXT_PREVIEW_LIMIT;
    const view: HTMLElement = (e === 'md' || e === 'markdown') ? renderMarkdown(text) : (pre.textContent = text, pre);
    if (view !== pre) pre.replaceWith(view);
    if (truncated) body.append(pendingNote(`showing the first ${fmtBytes(TEXT_PREVIEW_LIMIT)}.`));
  } catch {
    pre.textContent = 'could not load this file.';
  }
}
