// What every part of the folders page shares: the small helpers, the types, and the redraw hook.
import { h, clear } from './dom.js';
import { get, post } from './api.js';
import { enc } from './util.js';
import type { ApiError } from './api.js';
import type { FolderBrowse, FolderDetail } from './model.js';

let redraw: () => unknown = () => {};
/** Draws the page again (after a push, say). Set by the entry point for the route being shown. */
export const setRedraw = (fn: () => unknown) => { redraw = fn; };
export const render = () => redraw();

export type Side = 'mine' | 'theirs';

export type Choices = Record<string, string>;

export type OnChoose = (path: string, value: string) => void;

export type Redraw = () => void;

export interface FinishedMarker { mark(finished: string[]): void }

export interface FileRow { path: string; side: Side | 'both'; letter: string; kind?: string; op?: string }

interface PushResult { branched?: boolean; line?: string }

const STATE: Record<string, string> = {
  synced: 'in sync',
  pending: 'changed here',
  behind: 'node is ahead',
  diverged: 'diverged',
  line_gone: 'line gone',
  offline: 'node not reachable',
  folder_missing: 'folder not found',
  never_synced: 'never synced',
  error: 'could not check',
};

export const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

export const basename = (p: string) => p.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || p;
/** The same folder, however the path is written: slashes either way, a trailing one, a `\\?\` prefix,
 *  and (for a Windows path, where the filesystem ignores case) upper or lower case. */
export function sameDir(a: string, b: string) {
  const norm = (p: string) => {
    const s = p.replace(/^\\\\\?\\/, '').replace(/\\/g, '/').replace(/\/+$/, '');
    return /^[a-z]:/i.test(s) ? s.toLowerCase() : s;
  };
  return norm(a) === norm(b);
}

export const AUDIO = /\.(wav|mp3|flac|m4a|aac|ogg|opus|aif|aiff)$/i;

export const IMAGE = /\.(png|jpe?g|gif|webp)$/i;

export function ago(ts: number | null | undefined) {
  if (!ts) return 'never';
  const s = Math.max(0, Math.round(Date.now() / 1000 - ts));
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return `${Math.floor(s / 86400)} d ago`;
}

/** A folder state in words: "in sync", "diverged"... */
export const stateLabel = (state: string) => STATE[state] || state;

export const tag = (state: string) => h('span', { class: `sync-state ls-${state}` }, STATE[state] || state);

// Runs `work` for a button: disabled while it runs, errors shown in `errBox`.
export async function act(btn: HTMLButtonElement, errBox: HTMLElement, work: () => Promise<unknown>) {
  btn.disabled = true;
  errBox.textContent = '';
  try { await work(); } catch (e) { errBox.textContent = (e as Error).message; } finally { btn.disabled = false; }
}

// Whether a transfer that just failed left something to carry on from.
export const wasCutOff = (dir: string) => get<FolderDetail>(`/api/local/folder?dir=${enc(dir)}`).then((f) => !!f.interrupted, () => false);

// A button that asks "sure?" in place before doing something that replaces files.
export function confirmButton(label: string, question: string, onYes: () => unknown, cls = '') {
  const slot = h('span', { class: 'ls-confirm' });
  const ask = h('button', { class: `button ${cls}`.trim(), type: 'button', onclick: () => {
    clear(slot);
    slot.append(h('span', { class: 'muted' }, `${question} `),
      h('button', { class: 'button small', type: 'button', onclick: onYes }, 'yes'),
      ' ',
      h('button', { class: 'button small', type: 'button', onclick: () => { clear(slot); slot.append(ask); } }, 'no'));
  } }, label);
  slot.append(ask);
  return slot;
}

// Picks a folder on this computer (a browser cannot show real paths, so this asks the local
// server to list them). `onPick` gets the chosen path; a new name typed below it is created later.
export function pickFolder(start: string, onPick: (path: string) => void) {
  const overlay = h('div', { class: 'ls-modal', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'choose a folder' });
  const body = h('div', { class: 'ls-modal-body' });
  overlay.append(body);
  document.body.append(overlay);
  const close = () => overlay.remove();
  async function show(path: string | null | undefined) {
    clear(body);
    let r: FolderBrowse;
    try { r = await get<FolderBrowse>(`/api/local/browse${path ? `?path=${enc(path)}` : ''}`); } catch (e) {
      body.append(h('p', { class: 'error' }, (e as Error).message), h('button', { class: 'button small', type: 'button', onclick: close }, 'close'));
      return;
    }
    const name = h('input', { type: 'text', placeholder: 'or a new folder name', 'aria-label': 'new folder name' });
    body.append(
      h('p', null, h('strong', null, r.path)),
      h('p', { class: 'muted' }, 'click a folder to open it. "use" below picks the folder that is open, so open the one you want first.'),
      h('div', { class: 'ls-row' },
        r.parent ? h('button', { class: 'button small', type: 'button', onclick: () => show(r.parent) }, 'up') : null,
        h('button', { class: 'button small', type: 'button', onclick: () => show(r.home) }, 'home')),
      h('ul', { class: 'ls-dirs plain' }, r.dirs.map((d) =>
        h('li', null, h('button', { class: 'ls-dir', type: 'button', onclick: () => show(`${r.path.replace(/[\\/]$/, '')}/${d}`) }, `${d}/`)))),
      name,
      h('div', { class: 'ls-row' },
        h('button', { class: 'button primary', type: 'button', onclick: () => {
          const n = name.value.trim();
          close();
          onPick(n ? `${r.path.replace(/[\\/]$/, '')}/${n}` : r.path);
        } }, 'use this folder'),
        h('button', { class: 'button', type: 'button', onclick: close }, 'cancel')));
  }
  show(start);
}

// Pushes a folder. When the safety check refuses because most files would be removed, say so and
// offer to go ahead for a person who means it, instead of leaving them with an error they cannot act on.
export async function pushDir(dir: string, err: HTMLElement, redo: Redraw) {
  try {
    return await post<PushResult>('/api/local/push', { dir });
  } catch (e) {
    if (await wasCutOff(dir)) { redo(); return null; } // the page now offers resume, and says why
    if ((e as ApiError).status !== 409 || !/would remove/.test((e as Error).message)) throw e;
    err.textContent = (e as Error).message.replace(/\s*If it is really what you want, run again with --force\./, '');
    err.after(confirmButton('push anyway', 'remove those files from the node\'s next version?', async () => {
      try { await post('/api/local/push', { dir, force: true }); redo(); } catch (x) { err.textContent = (x as Error).message; }
    }));
    return null;
  }
}
