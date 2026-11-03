// File viewer: image, audio (waveform), video, text/markdown, or a download card.
import { h, clear, fmtBytes, shortId } from './dom.js';
import { urls } from './api.js';
import { fetchPreview } from './previews.js';
import { renderMarkdown } from './markdown.js';
import { waveformPlayer } from './waveform.js';
import { loadTrack, refreshDock } from './player.js';

let viewSeq = 0; // a newer viewer makes slower, older ones give up

const TEXT_PREVIEW_LIMIT = 1024 * 1024;
const BROWSER_IMAGES = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'avif']);
const ext = (path) => (path.includes('.') ? path.split('.').pop().toLowerCase() : '');

export function icon(entryOrKind) {
  switch (entryOrKind) {
    case 'dir': return '\u{1F4C1}';
    case 'image': return '\u{1F5BC}️';
    case 'audio': return '\u{1F3B5}';
    case 'video': return '\u{1F3AC}';
    case 'text': return '\u{1F4C4}';
    default: return '\u{1F4E6}';
  }
}

export function renderViewer(container, { project, ref, entry }) {
  const seq = ++viewSeq;
  clear(container);
  const name = entry.path.split('/').pop();
  const body = h('div', { class: 'viewer-body' });
  container.append(
    h('div', { class: 'viewer-head' },
      h('h2', null, name),
      h('div', { class: 'muted' }, `${fmtBytes(entry.size)} · ${shortId(entry.file_hash)}`),
      h('a', { class: 'button primary', href: urls.file(project, ref, entry.path, true) }, 'Download')),
    body);

  const fileUrl = urls.file(project, ref, entry.path);
  const e = ext(entry.path);
  if (entry.kind === 'image') showImage(body, project, ref, entry, fileUrl, e);
  else if (entry.kind === 'audio') showAudio(body, project, ref, entry, fileUrl, () => seq === viewSeq);
  else if (entry.kind === 'video') body.append(h('video', { controls: true, preload: 'metadata', src: fileUrl, class: 'media' }));
  else if (entry.kind === 'text') showText(body, entry, fileUrl, e);
  else body.append(h('div', { class: 'placeholder big' }, icon('other'), h('p', null, 'No preview for this file type.')));
}

function pendingNote(text) {
  return h('p', { class: 'muted status-note' }, text);
}

async function showImage(body, project, ref, entry, fileUrl, e) {
  if (BROWSER_IMAGES.has(e)) {
    body.append(h('img', { class: 'media image', src: fileUrl, alt: entry.path }));
    return;
  }
  const note = pendingNote('Preparing preview…');
  const img = h('img', { class: 'media image', alt: entry.path, hidden: true });
  body.append(note, img);
  const { state, res } = await fetchPreview(urls.preview(project, ref, entry.path, 'thumb1024'));
  if (state === 'ready') {
    img.src = URL.createObjectURL(await res.blob());
    img.hidden = false;
    note.remove();
  } else {
    note.textContent = state === 'failed' ? 'Preview failed. You can still download the file.' : 'No preview available.';
  }
}

// One line of facts from ffprobe, plus any tags. Everything goes in via textContent.
function audioDetails(m) {
  const bits = [];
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

async function showAudio(body, project, ref, entry, fileUrl, current) {
  const holder = h('div');
  const note = pendingNote('Generating waveform…');
  body.append(note, holder);
  // Metadata arrives on its own schedule; it never blocks or breaks the player.
  fetchPreview(urls.preview(project, ref, entry.path, 'meta')).then(async (r) => {
    if (r.state !== 'ready' || !current()) return;
    const box = audioDetails(await r.res.json());
    if (box) body.append(box);
  }).catch(() => {});
  const wave = await fetchPreview(urls.preview(project, ref, entry.path, 'waveform'));
  if (!current()) return;
  let src = fileUrl;
  let peaks = new Array(200).fill(0.04); // flat line when there is no waveform
  let duration = 0;
  if (wave.state === 'ready') {
    // Use the compressed proxy for playback if it is already built; the original otherwise.
    const proxy = await fetch(urls.preview(project, ref, entry.path, 'audio'), { credentials: 'same-origin', method: 'HEAD' }).catch(() => null);
    if (proxy && proxy.status === 200) src = urls.preview(project, ref, entry.path, 'audio');
    const data = await wave.res.json();
    peaks = data.peaks;
    duration = data.duration;
    note.remove();
  } else {
    note.textContent = wave.state === 'failed' ? 'Waveform unavailable (preview failed).' : 'Waveform unavailable.';
  }
  if (!current()) return;
  // Content-addressed: the same audio in another version or fork is the same track.
  const key = entry.file_hash;
  loadTrack({ key, title: entry.path.split('/').pop(), src, href: location.hash });
  holder.append(waveformPlayer({ key, peaks, duration }));
  refreshDock();
}

async function showText(body, entry, fileUrl, e) {
  const pre = h('pre', { class: 'text-preview' }, 'Loading…');
  body.append(pre);
  try {
    const res = await fetch(fileUrl, { credentials: 'same-origin', headers: { range: `bytes=0-${TEXT_PREVIEW_LIMIT - 1}` } });
    if (!res.ok) throw new Error(String(res.status));
    const text = await res.text();
    const truncated = entry.size > TEXT_PREVIEW_LIMIT;
    const view = (e === 'md' || e === 'markdown') ? renderMarkdown(text) : (pre.textContent = text, pre);
    if (view !== pre) pre.replaceWith(view);
    if (truncated) body.append(pendingNote(`Showing the first ${fmtBytes(TEXT_PREVIEW_LIMIT)}.`));
  } catch {
    pre.textContent = 'Could not load this file.';
  }
}
