// Files sent from the share sheet land here (sw.ts keeps them in IndexedDB): pick a project, then
// the ordinary upload dialog does the work, so chunking, resuming and naming stay in one place.
import { h, fmtBytes } from './dom.js';
import { get } from './api.js';
import { openUploadDialog } from './upload.js';
import type { UploadItem } from './uploadpick.js';
import type { Project } from './model.js';
import { FormError, errorText } from './util.js';

const DB = 'stemma-share-in';

interface Waiting { key: IDBValidKey; name: string; type: string; blob: Blob }

function db(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open(DB, 1);
    open.onupgradeneeded = () => { open.result.createObjectStore('files', { autoIncrement: true }); };
    open.onsuccess = () => resolve(open.result);
    open.onerror = () => reject(open.error);
    open.onblocked = () => reject(new FormError('the browser is holding the share store open'));
  });
}

async function waiting(): Promise<Waiting[]> {
  const d = await db();
  return new Promise((resolve, reject) => {
    const out: Waiting[] = [];
    const req = d.transaction('files').objectStore('files').openCursor();
    req.onsuccess = () => {
      const c = req.result;
      if (c) { out.push({ key: c.key, ...(c.value as Omit<Waiting, 'key'>) }); c.continue(); } else { d.close(); resolve(out); }
    };
    req.onerror = () => { d.close(); reject(req.error); };
  });
}

async function forget(keys: IDBValidKey[]) {
  const d = await db();
  await new Promise<void>((resolve, reject) => {
    const tx = d.transaction('files', 'readwrite');
    for (const k of keys) tx.objectStore('files').delete(k);
    tx.oncomplete = () => { d.close(); resolve(); };
    tx.onabort = () => { d.close(); reject(tx.error ?? new FormError('could not remove the waiting files')); };
  });
}

export async function shareInView(root: HTMLElement) {
  root.replaceChildren(h('p', { class: 'muted' }, 'looking…'));
  let files: Waiting[];
  let projects: Project[];
  try {
    files = await waiting();
    projects = files.length ? (await get<{ projects: Project[] }>('/api/projects')).projects.filter((p) => p.access !== 'viewer') : [];
  } catch (e) { root.replaceChildren(h('p', { class: 'error', role: 'alert' }, errorText(e))); return; }
  if (!files.length) {
    const failed = /[?&]failed=(\w+)/.exec(location.hash)?.[1];
    const why = failed === 'room' ? 'the shared files could not be kept: this device has no room.' : failed ? 'the shared files could not be kept by the browser. try sharing again.' : '';
    root.replaceChildren(h('h2', null, 'share into stemma'),
      ...(why ? [h('p', { class: 'error', role: 'alert' }, why)] : []),
      h('p', { class: 'muted share-empty' }, 'nothing is waiting. share a file to Stemma from another app and it appears here.'),
      h('a', { class: 'button', href: '#/' }, 'projects'));
    return;
  }
  const items: UploadItem[] = files.map((f) => ({ file: new File([f.blob], f.name, { type: f.type }), path: f.name }));
  const pick: HTMLSelectElement = h('select', { 'aria-label': 'Project' },
    h('option', { value: '' }, 'a new project…'),
    projects.map((p) => h('option', { value: p.name }, p.name)));
  const go = h('button', { type: 'button', class: 'button primary', onclick: () => {
    // `onDone` runs only after the version is saved, so the waiting copies can go then.
    openUploadDialog({ project: pick.value || null, items, newProject: !pick.value, onDone: (_line, project) => {
      forget(files.map((f) => f.key)).catch(() => {}).finally(() => { location.hash = `#/p/${encodeURIComponent(project)}`; });
    } });
  } }, 'upload');
  const problem = h('p', { class: 'error', role: 'alert' });
  const drop = h('button', { type: 'button', class: 'button', onclick: () => {
    forget(files.map((f) => f.key)).then(() => { location.hash = '#/'; }, (e) => { problem.textContent = errorText(e); });
  } }, 'discard');
  root.replaceChildren(h('h2', null, 'share into stemma'),
    h('ul', { class: 'share-waiting' }, files.map((f) => h('li', null, `${f.name} · ${fmtBytes(f.blob.size)}`))),
    h('label', null, 'into', pick), h('div', { class: 'row' }, go, drop), problem);
}
