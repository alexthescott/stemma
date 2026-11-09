// The "Get info" dialog for one or more files and folders of the shown version.
import { h, fmtBytes } from './dom.js';
import { fileMetaPanel } from './filemeta.js';
import { parentOf, baseName, within } from './editmodel.js';
import { kindLabel, plural } from './deskutil.js';
import type { DeskItem } from './deskplan.js';
import type { Tree } from './editmodel.js';
import type { FileMeta } from './filemeta.js';
import type { Kid } from './dom.js';

export interface InfoSource { staged: Tree; ref: string; meta: FileMeta | null; itemOf(path: string): DeskItem | undefined }

/** Files, folders and total size at `path` (a file, a folder, or '' for the top level). */
export function summarize(staged: Tree, path: string) {
  const f = staged.files.get(path);
  if (f) return { files: 1, folders: 0, size: f.size };
  const inside = (p: string) => !path || within(p, path);
  const out = { files: 0, folders: 0, size: 0 };
  for (const [k, e] of staged.files) if (inside(k)) { out.files++; out.size += e.size; }
  for (const d of staged.allDirs()) if (inside(d)) out.folders++;
  return out;
}

const STATE_TEXT: Record<string, string> = { new: 'new, not saved yet', edited: 'edited, not saved yet', moved: 'moved or renamed, not saved yet' };

/**
 * staged: the version with pending changes; ref: its snapshot id; meta: labels/notes (optional);
 * itemOf(path): the shown item for a path, if it is in the current folder.
 */
export function openInfo({ staged, ref, meta, itemOf }: InfoSource, paths: string[]) {
  const rows: HTMLElement[] = [];
  const add = (k: string, v: Kid) => rows.push(h('dt', null, k), h('dd', null, v));
  let extra: HTMLElement | null = null;
  if (paths.length === 1) {
    const path = paths[0];
    const f = staged.files.get(path);
    const it = itemOf(path) || { name: baseName(path), isDir: !f, kind: f?.kind, state: '' };
    add('name', baseName(path));
    add('kind', kindLabel(it));
    add('where', parentOf(path) || 'top level');
    if (f) {
      add('size', `${fmtBytes(f.size)} (${f.size.toLocaleString()} bytes)`);
      if (f.file_hash) add('content id', h('code', { class: 'hash' }, f.file_hash));
      else add('content id', 'made when this is saved');
      if (f.origin && f.origin !== path) add('was', f.origin);
      if (f.file_hash && meta) extra = fileMetaPanel(meta, f.file_hash);
    } else {
      const s = summarize(staged, path);
      add('contains', `${plural(s.files, 'file')}, ${plural(s.folders, 'folder')}`);
      add('size', `${fmtBytes(s.size)} (${s.size.toLocaleString()} bytes)`);
    }
    if (it.state) add('state', STATE_TEXT[it.state]);
    add('version', ref.slice(0, 8));
  } else {
    let files = 0, folders = 0, size = 0;
    for (const p of paths) { const s = summarize(staged, p); files += s.files; folders += s.folders + (staged.files.has(p) ? 0 : 1); size += s.size; }
    add('selection', plural(paths.length, 'item'));
    add('contains', `${plural(files, 'file')}, ${plural(folders, 'folder')}`);
    add('size', `${fmtBytes(size)} (${size.toLocaleString()} bytes)`);
  }
  const title = paths.length === 1 ? baseName(paths[0]) : `${paths.length} items`;
  const dialog: HTMLDialogElement = h('dialog', { class: 'wide info-dialog', 'aria-label': `Info: ${title}` },
    h('div', { class: 'stack' }, h('h2', null, title), h('dl', { class: 'info-grid' }, rows), extra,
      h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button primary', onclick: () => dialog.close() }, 'done'))));
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
}
