// In client mode a track plays from the linked folder when it holds the same bytes (content hash,
// src/client/localcopy.rs), else from the node. The check gets five seconds.
import { h } from './dom.js';
import { get, raw } from './api.js';
import { instance } from './instance.js';
import type { LocalPlayCheck, LocalPresent } from './model.js';

const CHECK_TIMEOUT_MS = 5000;
const TOAST_MS = 7000;

// Which of a project's files are kept here, asked once in a while rather than on every folder.
const PRESENT_TTL_MS = 30_000;
/** `hashes`: the content this computer's folders hold. `unsure`: paths whose content isn't known yet. */
export interface Kept { hashes: Set<string>; unsure: Set<string> }
const present = new Map<string, { at: number; answer: Promise<Kept | null> }>();

// What browsers can play from the original file, by extension. Formats only some browsers play are
// asked about (AIFF is Safari's); the rest go through the node's compressed copy as before.
const TYPES: Record<string, string> = {
  wav: 'audio/wav', mp3: 'audio/mpeg', flac: 'audio/flac', m4a: 'audio/mp4', aac: 'audio/mp4',
  ogg: 'audio/ogg', oga: 'audio/ogg', opus: 'audio/ogg', aif: 'audio/aiff', aiff: 'audio/aiff',
};
const probe = typeof Audio === 'undefined' ? null : new Audio();
const ext = (path: string) => (path.includes('.') ? path.split('.').pop()!.toLowerCase() : '');

export const playsFromFolders = () => instance().kind === 'client';

function playable(path: string) {
  const type = TYPES[ext(path)];
  return !!type && !!probe && probe.canPlayType(type) !== '';
}

export interface LocalWant {
  project: string;
  path: string; hash: string; size: number;
  /** `pinned`: the page was opened on this version on purpose (an older one). */
  snapshot: string; pinned: boolean;
}

const enc = (o: Record<string, string>) => new URLSearchParams(o).toString();
const params = (w: LocalWant) => enc({ project: w.project, path: w.path, hash: w.hash, size: String(w.size), snapshot: w.snapshot });

/** null: play from the node. A copy that should have been here and was not says so in a toast. */
export async function localSource(w: LocalWant): Promise<string | null> {
  if (!playsFromFolders() || !playable(w.path)) return null;
  const name = w.path.split('/').pop()!;
  const stop = new AbortController();
  const timer = setTimeout(() => stop.abort(), CHECK_TIMEOUT_MS);
  let r: LocalPlayCheck;
  try {
    const res = await raw(`/api/local/play/check?${params(w)}`, { signal: stop.signal });
    if (!res.ok) throw new Error(res.statusText);
    const body = await res.json() as Partial<LocalPlayCheck> | null;
    if (typeof body?.found !== 'boolean') throw new Error('the answer was not understood');
    r = body as LocalPlayCheck;
  } catch (e) {
    const late = stop.signal.aborted;
    present.delete(w.project);
    playToast(late ? `${name}: your synced folder didn’t answer in 5s. streaming from the node.`
      : `${name}: couldn’t look in your synced folder. streaming from the node.`);
    if (!late) console.warn('local play check failed', e);
    return null;
  } finally {
    clearTimeout(timer);
  }
  if (r.found) return `/api/local/play?${params(w)}`;
  // The folder no longer holds what the marks last said, perhaps: ask again next time.
  present.delete(w.project);
  if (r.reason === 'not-linked' || (w.pinned && !r.synced_here)) return null;
  playToast(r.reason === 'different'
    ? `${name}: your synced folder has a different version. streaming from the node.`
    : `${name}: not found in your synced folder. streaming from the node.`);
  return null;
}

function playToast(text: string) {
  document.querySelector('.play-toast')?.remove();
  const toast: HTMLDivElement = h('div', { class: 'undo-toast play-toast', role: 'status' }, h('span', null, text),
    h('button', { type: 'button', class: 'button small', 'aria-label': 'dismiss', onclick: () => toast.remove() }, '×'));
  document.body.append(toast);
  setTimeout(() => toast.remove(), TOAST_MS);
}

/** null when no folder follows it. */
export function keptHere(project: string): Promise<Kept | null> {
  if (!playsFromFolders()) return Promise.resolve(null);
  const kept = present.get(project);
  if (kept && Date.now() - kept.at < PRESENT_TTL_MS) return kept.answer;
  const answer = get<LocalPresent>(`/api/local/present?${enc({ project })}`)
    .then((r) => (r.linked ? { hashes: new Set(r.hashes), unsure: new Set(r.unsure) } : null), () => null);
  present.set(project, { at: Date.now(), answer });
  return answer;
}
